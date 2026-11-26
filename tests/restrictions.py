"""Learned-restriction proposals (ADRs 0047 and 0053).

A proposal records why an error recurs and which mechanism would prevent it.
It is advisory: only the local operator adopts its candidate policy through
`revise-policy`. Occurrences count once per run and subject, and only
confirmed causes count. A command proposal needs repeated wrong answers from
a trial runner, which this release does not ship; without one the error
stays a coverage gap.
"""

import json
import os
from pathlib import Path
import tempfile
import unittest
import uuid

from conformance import Fixture, opening, request, review_args, schema_errors, submit_review

TARGET = "refs/haydn-test/target"
POLICY = f'schema_version = 1\n[delivery]\ntarget_ref = "{TARGET}"\nrequired_verifiers = []\nindependent_review = false\n'
CHECK = ('[[verifications]]\nid = "check"\nstage = "verify"\nargv = ["/bin/sh", "verify.sh"]\n'
         'criterion = "CONTRIBUTING.md"\n')
FINDING = {
    "title": "The export total changes",
    "impact": "The original total of 3 is replaced by 7.",
    "location": {"side": "candidate", "path": "src/export.csv", "start_line": 2, "end_line": 2},
}
HEADER = {**FINDING, "title": "The export header changes"}


def finding(finding_id, run, cause="confirmed"):
    return {"run_id": run, "evidence": {"kind": "finding", "finding_id": finding_id}, "cause": cause}


def proposal(instances, mechanism="guidance", **extra):
    return {
        "requirement": "Exported totals stay stable",
        "cause": "The exporter recomputes totals from rounded values",
        "consequence": "Clients read a wrong total",
        "owner": "src/export.csv",
        "mechanism": mechanism,
        "instances": instances,
        **extra,
    }


class RestrictionTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-restrictions-")
        self.addCleanup(folder.cleanup)
        self.fixture = Fixture(folder.name)
        self.baseline = self.fixture.tree({
            ".haydn.toml": POLICY, "CONTRIBUTING.md": "Keep exported totals stable.\n",
            "src/export.csv": "id,total\n1,3\n",
        })
        self.fixture.git("update-ref", TARGET, self.baseline)
        self.run = self.open()

    def open(self):
        return self.fixture.request(opening(self.baseline))["run_id"]

    def revision(self, run=None):
        return self.fixture.request(request("inspect", run_id=run or self.run))["revision"]

    def review(self, subject, findings, run=None):
        run = run or self.run
        released = self.fixture.confirm((*review_args(self.fixture, "prepare", run), "--subject", subject),
                                        "review")
        self.assertEqual(released["disposition"], "evaluation_claimed", released)
        recorded = submit_review(self.fixture, run, released["evaluation_id"],
                                 {"findings": findings, "coverage_gaps": []}, attested=False)
        self.assertEqual(recorded["disposition"], "evaluation_recorded", recorded)
        return recorded["evaluation_id"]

    def candidate(self, total):
        return self.fixture.tree({"src/export.csv": f"id,total\n1,{total}\n"})

    def argv(self, run=None, request_id=None):
        run = run or self.run
        return ("propose-restriction", "--store", self.fixture.store, "--run", run,
                "--revision", self.revision(run), "--request-id", request_id or str(uuid.uuid4()))

    def propose(self, body, run=None, trials=None, check=True):
        env = None if trials is None else {"HAYDN_TEST_TRIALS": trials}
        result = self.fixture.cli(*self.argv(run), payload=json.dumps(body), env=env, check=check)
        if not check:
            return result
        response = json.loads(result.stdout)
        schema = json.loads(self.fixture.cli("schema", "propose-restriction-output").stdout)
        self.assertEqual(schema_errors(response, schema), [], "propose-restriction-output")
        return response

    def report(self, run=None):
        report = json.loads(self.fixture.cli("restrictions", "--store", self.fixture.store,
                                             "--run", run or self.run).stdout)
        schema = json.loads(self.fixture.cli("schema", "restrictions-output").stdout)
        self.assertEqual(schema_errors(report, schema), [], "restrictions-output")
        return report

    def test_occurrences_count_once_per_run_and_subject(self):
        first = self.review(self.candidate(7), [FINDING, HEADER])
        single = self.propose(proposal([finding(f"{first}.1", self.run), finding(f"{first}.2", self.run)]))
        self.assertEqual(single["disposition"], "rejected", single)
        self.assertIn("repeatable route", single["reason"])

        later = self.review(self.candidate(8), [FINDING])
        recorded = self.propose(proposal([
            finding(f"{first}.1", self.run), finding(f"{first}.2", self.run), finding(f"{later}.1", self.run),
        ]))
        self.assertEqual(recorded["disposition"], "restriction_proposed", recorded)
        made = recorded["proposal"]
        self.assertEqual(made["basis"], "recurring")
        self.assertEqual([len(occurrence["evidence"]) for occurrence in made["occurrences"]], [2, 1])
        self.assertEqual([occurrence["subject"] for occurrence in made["occurrences"]],
                         [self.candidate(7), self.candidate(8)])

    def test_only_confirmed_causes_count(self):
        first = self.review(self.candidate(7), [FINDING])
        later = self.review(self.candidate(8), [FINDING])
        none = self.propose(proposal([finding(f"{first}.1", self.run, "unconfirmed"),
                                      finding(f"{later}.1", self.run, "different")]))
        self.assertEqual(none["disposition"], "rejected", none)
        self.assertIn("no instance has a confirmed cause", none["reason"])

        routed = self.propose(proposal(
            [finding(f"{first}.1", self.run), finding(f"{later}.1", self.run, "unconfirmed")],
            route="Run the export twice and compare totals",
        ))
        self.assertEqual(routed["disposition"], "restriction_proposed", routed)
        made = routed["proposal"]
        self.assertEqual((made["basis"], len(made["occurrences"])), ("single_case", 1))
        self.assertEqual([entry["evidence"]["finding_id"] for entry in made["open_instances"]], [f"{later}.1"])
        excluded = self.propose(proposal(
            [finding(f"{first}.1", self.run), finding(f"{later}.1", self.run, "different")],
            route="Run the export twice and compare totals",
        ))
        self.assertEqual(len(excluded["proposal"]["excluded_instances"]), 1)

        unknown = self.propose(proposal([finding(f"{first}.9", self.run)], route="Repeat it"))
        self.assertEqual(unknown["disposition"], "rejected")
        empty = self.propose(proposal([]))
        self.assertEqual(empty["disposition"], "rejected")
        regression = self.propose(proposal([finding(f"{first}.1", self.run)], "regression_test", route="Repeat"))
        self.assertIn("demonstration", regression["reason"])

    def test_other_runs_of_the_repository_are_related(self):
        other = self.open()
        theirs = self.review(self.candidate(7), [FINDING], run=other)
        ours = self.review(self.candidate(8), [FINDING])
        recorded = self.propose(proposal([finding(f"{theirs}.1", other), finding(f"{ours}.1", self.run)]))
        self.assertEqual(recorded["disposition"], "restriction_proposed", recorded)
        self.assertEqual([occurrence["run_id"] for occurrence in recorded["proposal"]["occurrences"]],
                         [other, self.run])
        self.assertEqual(self.propose(proposal([finding(f"{theirs}.1", "missing")]))["disposition"], "rejected")

        related = self.report(other)
        self.assertEqual(related["proposals"], [])
        self.assertEqual([(entry["run_id"], entry["proposal_id"], entry["adoption"]["state"])
                          for entry in related["related"]],
                         [(self.run, recorded["proposal"]["proposal_id"], "outside_policy")])

    def test_a_command_needs_repeated_wrong_trials(self):
        evaluation = self.review(self.candidate(7), [FINDING])
        fact = {"fact": "Totals are exported unrounded", "command": "haydn-export --raw", "budget": 3}
        body = proposal([finding(f"{evaluation}.1", self.run)], "command", route="Ask for the total", fact=fact)

        pending = self.propose(body)
        self.assertEqual(pending["disposition"], "pending", pending)
        self.assertIn("coverage gap", pending["reason"])
        once = self.propose(body, trials="correct,wrong")
        self.assertEqual(once["disposition"], "rejected", once)
        self.assertIn("1 of 2 trials", once["reason"])
        exceeded = self.propose(body, trials="wrong,wrong,wrong,wrong", check=False)
        self.assertNotEqual(exceeded.returncode, 0)
        self.assertIn("trial budget", exceeded.stderr)
        unbounded = self.propose({**body, "fact": {**fact, "budget": 0}}, trials="wrong")
        self.assertEqual(unbounded["disposition"], "rejected")

        recorded = self.propose(body, trials="wrong,wrong,correct")
        self.assertEqual(recorded["disposition"], "restriction_proposed", recorded)
        self.assertEqual(recorded["proposal"]["evaluation"]["wrong"], 2)
        self.assertEqual(recorded["proposal"]["evaluation"]["grades"], ["wrong", "wrong", "correct"])

        forged = self.fixture.request(request(
            "submit", run_id=self.run, expected_revision=self.revision(),
            input={"kind": "propose_restriction", "proposal": body},
        ))
        self.assertEqual(forged["disposition"], "rejected", forged)
        guidance = self.propose({**body, "mechanism": "guidance"})
        self.assertIn("only a command proposal", guidance["reason"])

    def test_the_operator_adopts_a_candidate_policy(self):
        first = self.review(self.candidate(7), [FINDING])
        later = self.review(self.candidate(8), [FINDING])
        candidate = self.fixture.tree({"CONTRIBUTING.md": "Keep exported totals stable and unrounded.\n"})
        body = proposal([finding(f"{first}.1", self.run), finding(f"{later}.1", self.run)],
                        candidate_policy=candidate)
        same = self.propose({**body, "candidate_policy": self.baseline})
        self.assertEqual(same["disposition"], "rejected")

        request_id = str(uuid.uuid4())
        argv = self.argv(request_id=request_id)
        recorded = json.loads(self.fixture.cli(*argv, payload=json.dumps(body)).stdout)
        self.assertEqual(recorded["disposition"], "restriction_proposed", recorded)
        self.assertEqual(json.loads(self.fixture.cli(*argv, payload=json.dumps(body)).stdout), recorded)
        state = self.fixture.request(request("inspect", run_id=self.run))
        self.assertEqual(state["policy_tree"], self.baseline)
        listed = self.report()["proposals"]
        self.assertEqual([(entry["proposal_id"], entry["adoption"]) for entry in listed],
                         [(recorded["proposal"]["proposal_id"], {"state": "advisory"})])

        decision = str(uuid.uuid4())
        revised = self.fixture.confirm((
            "revise-policy", "--store", self.fixture.store, "--run", self.run, "--revision", self.revision(),
            "--request-id", decision, "--policy-ref", candidate, "--reason", "Adopt the proposed guidance",
        ), "revise")
        self.assertEqual(revised["disposition"], "policy_revised", revised)
        self.assertEqual(self.report()["proposals"][0]["adoption"],
                         {"state": "adopted", "policy_request_id": decision})


class DemonstrationTests(unittest.TestCase):
    """A check is proposed only with a known failure and a valid control."""

    @unittest.skipUnless(os.environ.get("HAYDN_TEST_RUNNER"), "requires a local Docker runner")
    def test_a_check_is_demonstrated_before_its_policy_is_proposed(self):
        runner = json.loads(os.environ["HAYDN_TEST_RUNNER"])
        folder = tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-restrictions-")
        self.addCleanup(folder.cleanup)
        fixture = Fixture(folder.name)
        baseline = fixture.tree({
            ".haydn.toml": "schema_version = 1\n" + CHECK, "CONTRIBUTING.md": "Totals stay 3.\n",
            "verify.sh": 'IFS= read -r total < src/total\ntest "$total" = 3\n', "src/total": "3\n",
        })
        broken = fixture.tree({"src/total": "7\n"})
        run = fixture.request(opening(baseline))["run_id"]

        def state():
            return fixture.request(request("inspect", run_id=run))

        def attempt(subject):
            reserved = fixture.request(request("submit", run_id=run, expected_revision=state()["revision"],
                                               input={"kind": "reserve", "verifier": "check", "subject": subject}))
            self.assertEqual(reserved["disposition"], "reserved", reserved)
            self.assertEqual(fixture.approve(run, reserved["attempt_id"], runner)["disposition"], "approved")
            fixture.request(request("launch", run_id=run, attempt_id=reserved["attempt_id"]), runner)
            return reserved["attempt_id"]

        failure, control = attempt(broken), attempt(baseline)
        self.assertEqual([entry["receipt"]["outcome"] for entry in state()["attempts"]],
                         ["command_failed", "command_succeeded"])
        required = fixture.tree({".haydn.toml": "schema_version = 1\n[delivery]\ntarget_ref = \"refs/t\"\n"
                                 "required_verifiers = [\"check\"]\nindependent_review = false\n" + CHECK})
        dropped = fixture.tree({".haydn.toml": "schema_version = 1\n"})

        def propose(demonstration, policy):
            body = proposal([{"run_id": run, "evidence": {"kind": "attempt", "attempt_id": failure},
                              "cause": "confirmed"}], "regression_test", route="Export a total of 7",
                            demonstration=demonstration, candidate_policy=policy)
            return json.loads(fixture.cli("propose-restriction", "--store", fixture.store, "--run", run,
                                          "--revision", state()["revision"], "--request-id", str(uuid.uuid4()),
                                          payload=json.dumps(body)).stdout)

        swapped = propose({"known_failure": control, "valid_control": failure}, required)
        self.assertIn("did not fail", swapped["reason"])
        missing = propose({"known_failure": failure, "valid_control": control}, dropped)
        self.assertIn("does not declare the demonstrated check", missing["reason"])
        recorded = propose({"known_failure": failure, "valid_control": control}, required)
        self.assertEqual(recorded["disposition"], "restriction_proposed", recorded)
        made = recorded["proposal"]
        self.assertEqual((made["demonstration"]["failure_subject"], made["demonstration"]["control_subject"]),
                         (broken, baseline))
        self.assertEqual(made["candidate"]["policy_tree"], required)
        self.assertEqual(state()["policy_tree"], baseline)


if __name__ == "__main__":
    unittest.main()
