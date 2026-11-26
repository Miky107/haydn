"""Scope and review conformance (ADR 0017): changes outside the run's scope
and undisposed review findings hold delivery and show in `status`."""

import json
import tempfile
import unittest
import uuid
from pathlib import Path

from conformance import Fixture, opening, request, review_args, schema_errors, submit_review


TARGET = "refs/haydn-test/target"
POLICY = f'schema_version = 1\n[delivery]\ntarget_ref = "{TARGET}"\nrequired_verifiers = []\nindependent_review = false\n'
GUIDE = "# Guide\n\nExport  the  totals.\n"
FINDING = {
    "title": "The export total changes",
    "impact": "The original total of 3 is replaced by 7.",
    "location": {"side": "candidate", "path": "src/export.csv", "start_line": 2, "end_line": 2},
}


class FindingTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory(dir=Path.home())
        self.addCleanup(folder.cleanup)
        self.fixture = Fixture(folder.name)
        self.baseline = self.fixture.tree({
            ".haydn.toml": POLICY, "CONTRIBUTING.md": "Keep exported totals stable.\n",
            "src/export.csv": "id,total\n1,3\n", "docs/guide.md": GUIDE,
        })
        self.fixture.git("update-ref", TARGET, self.baseline)

    def open(self, existing_work=None):
        opened = opening(self.baseline)
        if existing_work:
            opened["input"]["existing_work"] = existing_work
        self.run = self.fixture.request(opened)["run_id"]
        return self.run

    def revision(self):
        return self.fixture.request(request("inspect", run_id=self.run))["revision"]

    def submit(self, kind, **values):
        return self.fixture.request(request(
            "submit", run_id=self.run, expected_revision=self.revision(), input={"kind": kind, **values},
        ))

    def preview(self, subject):
        return self.fixture.request(request("inspect", run_id=self.run, delivery_subject=subject))

    def reasons(self, subject):
        return {block["requirement"]: block["reason"] for block in self.preview(subject)["evidence"]["blockers"]}

    def report(self, command, name):
        report = json.loads(self.fixture.cli(command, "--store", self.fixture.store, "--run", self.run).stdout)
        schema = json.loads(self.fixture.cli("schema", name).stdout)
        self.assertEqual(schema_errors(report, schema), [], name)
        return report

    def status(self):
        return self.report("status", "status-output")

    def review(self, subject, findings):
        released = self.fixture.confirm((*review_args(self.fixture, "prepare", self.run), "--subject", subject),
                                        "review")
        self.assertEqual(released["disposition"], "evaluation_claimed", released)
        recorded = submit_review(self.fixture, self.run, released["evaluation_id"],
                                 {"findings": findings, "coverage_gaps": []}, attested=False)
        self.assertEqual(recorded["disposition"], "evaluation_recorded", recorded)
        return recorded["evaluation_id"]

    def dispose(self, finding, disposition):
        return self.submit("dispose_finding", finding_id=finding, criterion="CONTRIBUTING.md",
                           disposition=disposition)

    def operator(self, finding, *action, word):
        return self.fixture.confirm((
            "dispose-finding", "--store", self.fixture.store, "--run", self.run, "--finding", finding,
            "--criterion", "CONTRIBUTING.md", "--revision", self.revision(), "--request-id", str(uuid.uuid4()),
            *action,
        ), word)

    def raised(self):
        """A run with one undisposed finding on an in-scope candidate."""
        self.open()
        self.candidate = self.fixture.tree({"src/export.csv": "id,total\n1,7\n"})
        evaluation = self.review(self.candidate, [FINDING])
        return f"{evaluation}.1"

    def test_an_unrelated_reformat_holds_delivery_until_reverted(self):
        self.open()
        reformatted = self.fixture.tree({"src/export.csv": "id,total\n1,4\n",
                                         "docs/guide.md": "# Guide\n\nExport the totals.\n"})
        held = self.preview(reformatted)
        self.assertEqual(held["disposition"], "delivery_pending")
        self.assertEqual(self.reasons(reformatted), {"scope": "candidate_outside_run_scope"})
        self.assertEqual(held["evidence"]["out_of_scope"],
                         [{"path": "docs/guide.md", "owner": "run", "in_scope": False}])

        reconciled = self.submit("reconcile_scope", subject=reformatted)
        self.assertEqual(reconciled["disposition"], "scope_reconciled", reconciled)
        self.assertEqual(reconciled["blocking"], ["docs/guide.md"])
        action = self.status()["next_action"]
        self.assertEqual(action["action"], "resolve_scope")
        self.assertEqual((action["subject"], action["paths"], action["ownership_unresolved"]),
                         (reformatted, ["docs/guide.md"], []))
        self.assertEqual([command["actor"] for command in action["commands"]], ["agent", "operator"])
        self.assertEqual(action["commands"][1]["argv"][1], "revise-scope")

        corrected = self.fixture.tree({"docs/guide.md": GUIDE})
        self.assertEqual(self.preview(corrected)["disposition"], "delivery_ready")
        self.assertEqual(self.submit("reconcile_scope", subject=corrected)["blocking"], [])
        self.assertEqual(self.status()["next_action"]["action"], "select_verifier")

    def test_a_scope_revision_covers_the_change(self):
        self.open()
        reformatted = self.fixture.tree({"docs/guide.md": "# Guide\n"})
        self.submit("reconcile_scope", subject=reformatted)
        self.assertEqual(self.status()["next_action"]["action"], "resolve_scope")
        revised = self.fixture.confirm(self.fixture.scope_revision_argv(
            self.run, self.revision(), ["src", "docs"], "The guide documents the export"), "revise")
        self.assertEqual(revised["disposition"], "scope_revised")
        self.assertEqual(self.status()["next_action"]["action"], "select_verifier")
        self.assertEqual(self.reasons(reformatted), {})

    def test_existing_work_outside_the_scope_is_preserved(self):
        user_edit = self.fixture.tree({"docs/guide.md": "# Guide\n\nUser notes.\n"})
        self.open(existing_work=user_edit)
        candidate = self.fixture.tree({"src/export.csv": "id,total\n1,4\n"})
        kept = self.preview(candidate)
        self.assertEqual(kept["disposition"], "delivery_ready", kept)
        self.assertEqual(kept["evidence"]["out_of_scope"],
                         [{"path": "docs/guide.md", "owner": "existing_work", "in_scope": False}])

        overlapping = self.fixture.tree({"docs/guide.md": "# Guide\n\nUser notes, reworded.\n"})
        self.assertEqual(self.reasons(overlapping), {"scope": "ownership_unresolved"})
        self.submit("reconcile_scope", subject=overlapping)
        action = self.status()["next_action"]
        self.assertEqual((action["action"], action["paths"], action["ownership_unresolved"]),
                         ("resolve_scope", [], ["docs/guide.md"]))

        reverted = self.fixture.tree({"docs/guide.md": GUIDE})
        self.assertEqual(self.reasons(reverted), {"scope": "candidate_outside_run_scope"})

    def scope_review(self, *subject):
        report = json.loads(self.fixture.cli("scope-review", "--store", self.fixture.store, "--run", self.run,
                                             *subject).stdout)
        schema = json.loads(self.fixture.cli("schema", "scope-review-output").stdout)
        self.assertEqual(schema_errors(report, schema), [], "scope-review-output")
        return report

    def test_a_scope_review_groups_the_changes_outside_the_scope(self):
        user_edit = self.fixture.tree({"docs/guide.md": "# Guide\n\nUser notes.\n"})
        self.open(existing_work=user_edit)
        missing = self.fixture.cli("scope-review", "--store", self.fixture.store, "--run", self.run, check=False)
        self.assertNotEqual(missing.returncode, 0)

        candidate = self.fixture.tree({"src/export.csv": "id,total\n1,4\n", "notes/a.md": "a\n",
                                       "notes/b.md": "b\n", "README.md": "r\n"})
        packet = self.scope_review("--subject", candidate)
        self.assertEqual((packet["subject"], packet["basis"], packet["preserved"]),
                         (candidate, "directory", ["docs/guide.md"]))
        self.assertEqual([(group["id"], group["paths"], group["owners"]) for group in packet["groups"]],
                         [("group-1", ["README.md"], ["run"]), ("group-2", ["notes/a.md", "notes/b.md"], ["run"])])
        resolutions = packet["groups"][1]["resolutions"]
        self.assertEqual([resolution["kind"] for resolution in resolutions], ["remove_change", "expand_scope"])
        self.assertEqual(resolutions[1]["scope"], ["notes/a.md", "notes/b.md", "src"])
        self.assertEqual(resolutions[1]["command"]["actor"], "operator")
        argv = [argument.replace("REQUEST_UUID", str(uuid.uuid4())).replace("REASON", "The notes explain it")
                for argument in resolutions[1]["command"]["argv"][1:]]
        self.assertEqual(self.fixture.confirm(argv, "revise")["disposition"], "scope_revised")

        overlapping = self.fixture.tree({"docs/guide.md": "# Guide\n\nUser notes, reworded.\n"})
        self.submit("reconcile_scope", subject=overlapping)
        packet = self.scope_review()
        self.assertEqual((packet["subject"], packet["preserved"]), (overlapping, []))
        self.assertEqual([(group["paths"], group["owners"], group["resolutions"][0]["kind"])
                          for group in packet["groups"]],
                         [(["README.md"], ["run"], "remove_change"),
                          (["docs/guide.md"], ["ambiguous"], "resolve_ownership")])

    def test_an_undisposed_finding_holds_delivery_and_names_its_commands(self):
        finding = self.raised()
        self.assertEqual(self.reasons(self.candidate), {f"finding:{finding}": "finding_undisposed"})
        status = self.status()
        self.assertEqual(status["open_findings"], [{
            "finding_id": finding, "subject": self.candidate, "title": FINDING["title"],
            "path": "src/export.csv", "unresolved": False,
        }])
        action = status["next_action"]
        self.assertEqual((action["action"], action["finding_ids"]), ("dispose_findings", [finding]))
        self.assertEqual([(command["actor"], command["argv"][1]) for command in action["commands"]], [
            ("agent", "findings"), ("agent", "coordinator"),
            ("operator", "dispose-finding"), ("operator", "dispose-finding"),
        ])
        listed = self.report("findings", "findings-output")["findings"]
        self.assertEqual([(entry["finding_id"], entry["disposition"]) for entry in listed], [(finding, None)])
        self.assertIn("CONTRIBUTING.md", listed[0]["criteria"])

        refuted = {"kind": "refuted", "reason": "Not a defect", "evidence": {"kind": "evaluation", "evaluation_id": "x"}}
        self.assertEqual(self.dispose(finding, refuted)["disposition"], "rejected")
        deferred = {"kind": "deferred", "reason": "Later", "scope": "export", "revisit": "next release"}
        self.assertEqual(self.dispose(finding, deferred)["disposition"], "rejected")
        unknown = self.dispose(f"{finding}0", {"kind": "unresolved", "reason": "Open"})
        self.assertEqual(unknown["disposition"], "rejected")

    def test_continue_hands_scope_and_finding_holds_to_the_agent(self):
        finding = self.raised()
        stopped = self.report_continue()
        self.assertEqual((stopped["stop"]["reason"], stopped["next_action"]["action"]),
                         ("needs_agent", "dispose_findings"))
        self.assertEqual(stopped["next_action"]["finding_ids"], [finding])
        self.dispose(finding, {"kind": "unresolved", "reason": "The budget ran out"})
        self.submit("reconcile_scope", subject=self.fixture.tree({"docs/guide.md": "# Guide\n"}))
        stopped = self.report_continue()
        self.assertEqual((stopped["stop"]["reason"], stopped["next_action"]["action"]),
                         ("needs_agent", "resolve_scope"))

    def report_continue(self):
        report = json.loads(self.fixture.cli("continue", "--store", self.fixture.store, "--run", self.run, "--request-id", str(uuid.uuid4()),
                                             "--max-transitions", "4").stdout)
        schema = json.loads(self.fixture.cli("schema", "continue-output").stdout)
        self.assertEqual(schema_errors(report, schema), [], "continue-output")
        self.assertEqual(report["transitions"], [])
        return report

    def test_an_unresolved_finding_is_preserved(self):
        finding = self.raised()
        kept = self.dispose(finding, {"kind": "unresolved", "reason": "The budget ran out"})
        self.assertEqual(kept["disposition"], "finding_disposed", kept)
        self.assertEqual(kept["finding"]["authority"], "agent")
        self.assertEqual(self.reasons(self.candidate), {f"finding:{finding}": "finding_unresolved"})
        status = self.status()
        self.assertTrue(status["open_findings"][0]["unresolved"])
        self.assertEqual(status["next_action"]["action"], "select_verifier")

    def test_a_correction_is_verified_on_a_later_candidate(self):
        finding = self.raised()
        raised_by = finding.rsplit(".", 1)[0]
        fixed = self.fixture.tree({"src/export.csv": "id,total\n1,3\n\n"})

        def corrected(subject, evaluation):
            return self.dispose(finding, {"kind": "corrected", "subject": subject,
                                          "verified_by": {"kind": "evaluation", "evaluation_id": evaluation}})

        self.assertEqual(corrected(self.candidate, raised_by)["disposition"], "rejected")
        self.assertEqual(corrected(fixed, raised_by)["disposition"], "rejected")
        clean = self.review(fixed, [])
        recorded = corrected(fixed, clean)
        self.assertEqual(recorded["disposition"], "finding_disposed", recorded)
        self.assertEqual(recorded["finding"]["disposition"]["kind"], "corrected")
        self.assertEqual(self.reasons(fixed), {})
        self.assertEqual(self.status()["open_findings"], [])

        later = self.fixture.tree({"src/export.csv": "id,total\n1,9\n"})
        self.assertEqual(self.reasons(later), {f"finding:{finding}": "finding_disposition_stale"})
        unrelated = self.fixture.tree({"src/export.csv": "id,total\n1,3\n\n", "src/notes.txt": "x\n"})
        self.assertEqual(self.reasons(unrelated), {})
        repeated = self.review(later, [FINDING])
        self.assertEqual(corrected(later, repeated)["disposition"], "rejected")

    def test_the_operator_refutes_a_finding_with_evidence(self):
        finding = self.raised()
        clean = self.review(self.candidate, [])
        command = next(command for command in self.status()["next_action"]["commands"]
                       if "refute" in command["argv"])
        argv = [argument.replace("REASON", "The total is intended").replace("EVALUATION_ID", clean)
                for argument in command["argv"][1:]]
        refuted = self.fixture.confirm(argv, "refute")
        self.assertEqual(refuted["disposition"], "finding_disposed", refuted)
        self.assertEqual((refuted["finding"]["disposition"]["kind"], refuted["finding"]["authority"]),
                         ("refuted", "local_operator"))
        self.assertEqual(self.reasons(self.candidate), {})
        later = self.fixture.tree({"src/export.csv": "id,total\n1,8\n"})
        self.assertEqual(self.reasons(later), {f"finding:{finding}": "finding_disposition_stale"})

    def test_the_operator_defers_a_finding(self):
        finding = self.raised()
        deferred = self.operator(finding, "defer", "--reason", "Tracked separately", "--scope", "export totals",
                                 "--revisit", "before the next release", word="defer")
        self.assertEqual(deferred["disposition"], "finding_disposed", deferred)
        self.assertEqual((deferred["finding"]["disposition"]["kind"], deferred["finding"]["authority"]),
                         ("deferred", "local_operator"))
        later = self.fixture.tree({"src/export.csv": "id,total\n1,8\n"})
        self.assertEqual(self.reasons(later), {})
        listed = self.report("findings", "findings-output")["findings"]
        self.assertEqual(listed[0]["disposition"]["disposition"]["revisit"], "before the next release")

        refused = self.operator(finding, "refute", "--reason", "No evidence", "--attempt", "missing", word="refute")
        self.assertEqual(refused["disposition"], "rejected")


if __name__ == "__main__":
    unittest.main()
