import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
import uuid

from conformance import Fixture, opening, request, schema_errors


POLICY = (
    'schema_version = 1\n'
    '[[verifications]]\nid = "export"\nstage = "verify"\n'
    'argv = ["/bin/sh", "verify.sh"]\ncriterion = "CONTRIBUTING.md"\n'
    '[verifications.case_report]\nformat = "tap13"\n'
    'required_cases = ["populated", "empty"]\nverifier_inputs = ["verify.sh"]\n'
    '[verifications.case_report.case_inputs]\n'
    'populated = ["src/populated.csv"]\nempty = ["src/empty.csv"]\n'
    '[[verifications]]\nid = "smoke"\nstage = "verify"\nfresh_execution = true\n'
    'argv = ["/bin/sh", "smoke.sh"]\ncriterion = "CONTRIBUTING.md"\n'
)
FILES = {
    "CONTRIBUTING.md": "Verify with /bin/sh verify.sh and /bin/sh smoke.sh.\n",
    ".haydn.toml": POLICY,
    ".gitignore": "src/local.csv\n",
    "src/populated.csv": "id,total\n1,7\n",
    "src/empty.csv": "id,total\n",
    "verify.sh": "printf 'TAP version 13\\n1..2\\nok 1 - populated\\nok 2 - empty\\n'\n",
    "smoke.sh": "true\n",
}


def blob(text):
    data = text.encode()
    return hashlib.sha1(b"blob %d\0" % len(data) + data).hexdigest()


class PreviewTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-preview-")
        self.addCleanup(folder.cleanup)
        self.fixture = Fixture(folder.name)
        self.baseline = self.fixture.tree(FILES)
        self.run = self.fixture.request(opening(self.baseline))["run_id"]

    def checked(self, name, output):
        schema = json.loads(self.fixture.cli("schema", name).stdout)
        self.assertEqual(schema_errors(output, schema), [], name)
        self.assertNotEqual(schema_errors({}, schema), [], name)
        return output

    def preview(self, *candidate, request_id=None):
        return self.checked("preview-output", json.loads(self.fixture.cli(
            "preview", "--store", self.fixture.store, "--run", self.run,
            "--request-id", request_id or str(uuid.uuid4()), *candidate,
        ).stdout))

    def show(self, digest):
        return self.checked("artifact-show-output", json.loads(self.fixture.cli(
            "artifact", "show", "--store", self.fixture.store, "--digest", digest,
        ).stdout))

    def state(self):
        return self.fixture.request(request("inspect", run_id=self.run))

    def checkout(self):
        files = {
            str(path.relative_to(self.fixture.repo)): path.read_bytes()
            for path in self.fixture.repo.rglob("*")
            if path.is_file() and ".git" not in path.relative_to(self.fixture.repo).parts
        }
        objects = self.fixture.git("count-objects", "-v")
        return files, self.fixture.git("ls-files", "--stage"), objects

    def verify(self, verifier, runner):
        reserved = self.fixture.request(request(
            "submit", run_id=self.run, expected_revision=self.state()["revision"],
            input={"kind": "reserve", "verifier": verifier, "subject": self.baseline},
        ))
        attempt = reserved["attempt_id"]
        self.fixture.approve(self.run, attempt, runner)
        self.fixture.request(request("launch", run_id=self.run, attempt_id=attempt), runner)
        return attempt

    def test_views_report_their_own_content_and_inputs(self):
        changes = {check["verifier"]: check for check in self.preview("--subject", self.baseline)["checks"]}
        self.assertEqual(changes["export"]["decision"], "run_required")
        self.assertEqual(changes["export"]["status"], "receipt_missing")
        self.assertEqual(changes["smoke"]["decision"], "fresh_execution_required")

        self.fixture.tree({"src/empty.csv": "total,id\n"})
        (self.fixture.repo / "src/empty.csv").write_text("id,total,note\n")
        (self.fixture.repo / "verify.sh").write_text("exit 1\n")
        staged = self.preview("--staged")
        working = self.preview("--working-tree")
        self.assertEqual(staged["subject"]["view"], "staged")
        self.assertEqual(working["subject"]["view"], "working_tree")
        self.assertNotEqual(staged["subject"]["identity"], working["subject"]["identity"])
        [delta] = staged["checks"][0]["verifier_inputs"]
        self.assertEqual(delta, {
            "path": "src/empty.csv", "status": "M", "role": "case_input", "case": "empty",
            "policy_object": blob("id,total\n"), "subject_object": blob("total,id\n"),
        })
        deltas = {item["path"]: item for item in working["checks"][0]["verifier_inputs"]}
        self.assertEqual(deltas["src/empty.csv"]["subject_object"], blob("id,total,note\n"))
        self.assertEqual(deltas["verify.sh"]["role"], "verifier_input")
        self.assertEqual(staged["outside_scope"], [])
        self.assertEqual(working["outside_scope"], ["verify.sh"])

        (self.fixture.repo / "src/local.csv").write_text("ignored\n")
        included = self.preview("--working-tree", "--include", "src/local.csv")
        self.assertEqual(included["subject"]["included"], ["src/local.csv"])
        self.assertNotEqual(included["subject"]["identity"], working["subject"]["identity"])
        [manifest] = included["subject"]["artifacts"]
        self.assertEqual(manifest["role"], "subject_manifest")
        self.assertTrue(manifest["stored"])
        entries = json.loads(self.show(manifest["digest"])["content"])["entries"]
        self.assertIn({"path": "src/local.csv", "kind": "file", "object": blob("ignored\n")}, entries)
        missing = self.preview("--working-tree", "--include", "src/absent.csv")
        self.assertEqual(missing["subject"]["unresolved"], [{"path": "src/absent.csv", "reason": "missing"}])

    def entries(self, report):
        [manifest] = [item for item in report["subject"]["artifacts"] if item["role"] == "subject_manifest"]
        content = json.loads(self.show(manifest["digest"])["content"])
        return {entry["path"]: entry for entry in content["entries"]}

    def test_included_directories_expand_in_order_and_honour_ignores(self):
        repo = Path(self.fixture.repo)
        (repo / ".git/info/exclude").write_text("*.log\ncache/\n")
        for name in ("extra/two.csv", "extra/one.csv", "extra/skip.log", "extra/deep/three.csv", "cache/data.bin"):
            (repo / name).parent.mkdir(parents=True, exist_ok=True)
            (repo / name).write_text(name + "\n")
        report = self.preview("--working-tree", "--include", "extra", "--include", "cache")
        self.assertEqual(report["subject"]["included"], ["cache", "extra"])
        untracked = sorted(path for path in self.entries(report) if path.startswith(("extra/", "cache/")))
        self.assertEqual(untracked, ["cache/data.bin", "extra/deep/three.csv", "extra/one.csv", "extra/two.csv"])
        named = self.preview("--working-tree", "--include", "extra", "--include", "extra/skip.log")
        self.assertIn("extra/skip.log", self.entries(named))
        self.assertNotEqual(named["subject"]["identity"], report["subject"]["identity"])

    def test_working_tree_identities_follow_git_settings(self):
        repo = Path(self.fixture.repo)
        self.fixture.git("config", "core.fileMode", "false")
        (repo / "verify.sh").chmod(0o755)
        report = self.preview("--working-tree")
        self.assertEqual(self.entries(report)["verify.sh"]["kind"], "file")
        self.assertEqual(report["checks"][0]["verifier_inputs"], [])

        self.fixture.git("config", "filter.upper.clean", "tr a-z A-Z")
        (repo / ".git/info/attributes").write_text("src/*.csv filter=upper\n")
        self.fixture.git("config", "core.autocrlf", "true")
        (repo / "notes.txt").write_bytes(b"one\r\ntwo\r\n")
        report = self.preview("--working-tree", "--include", "notes.txt")
        entries = self.entries(report)
        self.assertEqual(entries["src/empty.csv"]["object"], blob("ID,TOTAL\n"))
        self.assertEqual(entries["src/empty.csv"]["object"], self.fixture.git("hash-object", "src/empty.csv"))
        self.assertEqual(entries["notes.txt"]["object"], blob("one\ntwo\n"))
        deltas = {item["path"]: item["subject_object"] for item in report["checks"][0]["verifier_inputs"]}
        self.assertEqual(deltas, {"src/empty.csv": blob("ID,TOTAL\n"), "src/populated.csv": blob("ID,TOTAL\n1,7\n")})

    def test_each_preview_keeps_its_artifacts(self):
        repo = Path(self.fixture.repo)
        (repo / "notes.txt").write_text("first\n")
        first = self.preview("--working-tree", "--include", "notes.txt", request_id="first")
        (repo / "notes.txt").write_text("second\n")
        second = self.preview("--working-tree", "--include", "notes.txt", request_id="second")
        self.assertNotEqual(first["preview_id"], second["preview_id"])
        [one], [two] = first["subject"]["artifacts"], second["subject"]["artifacts"]
        self.assertNotEqual(one["digest"], two["digest"])
        for report, manifest in ((first, one), (second, two)):
            [reference] = self.show(manifest["digest"])["references"]
            self.assertEqual(reference["preview_id"], report["preview_id"])
        self.assertEqual(self.entries(first)["notes.txt"]["object"], blob("first\n"))

        (repo / "notes.txt").write_text("first\n")
        again = self.preview("--working-tree", "--include", "notes.txt", request_id="first")
        self.assertEqual(again["preview_id"], first["preview_id"])
        status = self.checked("status-output", json.loads(self.fixture.cli(
            "status", "--store", self.fixture.store, "--run", self.run,
        ).stdout))
        self.assertEqual(
            [(item["preview_id"], item["digest"]) for item in status["previews"]],
            [(first["preview_id"], one["digest"]), (second["preview_id"], two["digest"])],
        )

    def test_staged_view_reports_unmerged_paths(self):
        before = self.fixture.git("ls-files", "--stage", "src/empty.csv").split()[1]
        self.fixture.git("update-index", "--force-remove", "src/empty.csv")
        stages = "".join(f"100644 {before} {stage}\tsrc/empty.csv\n" for stage in (1, 2, 3))
        subprocess.run(["/usr/bin/git", "-C", self.fixture.repo, "update-index", "--index-info"],
                       input=stages, text=True, check=True)
        staged = self.preview("--staged")
        self.assertEqual(staged["subject"]["unresolved"], [{"path": "src/empty.csv", "reason": "unmerged"}])
        export = staged["checks"][0]
        self.assertEqual(export["verifier_inputs"][0]["status"], "U")

    @unittest.skipUnless(os.environ.get("HAYDN_TEST_RUNNER"), "requires a local Docker runner")
    def test_a_patch_reuses_unaffected_cases_without_touching_the_checkout(self):
        runner = json.loads(os.environ["HAYDN_TEST_RUNNER"])
        exported = self.verify("export", runner)
        smoked = self.verify("smoke", runner)
        self.assertEqual(self.state()["attempts"][-1]["disposition"], "finished")
        current = {check["verifier"]: check for check in self.preview("--subject", self.baseline)["checks"]}
        self.assertEqual(current["export"]["decision"], "receipt_applicable")
        self.assertEqual(current["export"]["attempt_id"], exported)
        self.assertEqual(current["smoke"]["decision"], "fresh_execution_required")
        self.assertEqual(current["smoke"]["attempt_id"], smoked)

        changed = self.fixture.tree({"src/empty.csv": "total,id\n"})
        self.fixture.tree({"src/empty.csv": FILES["src/empty.csv"]})
        patch = self.fixture.git("diff", "--binary", self.baseline, changed) + "\n"
        patch_file = Path(self.fixture.repo).parent / "empty.patch"
        patch_file.write_text(patch)
        before, revision = self.checkout(), self.state()["revision"]
        previewed = self.preview("--patch", str(patch_file), "--base", self.baseline)
        self.assertEqual(self.checkout(), before)
        self.assertEqual(self.state()["revision"], revision)
        self.assertEqual(len(self.state()["attempts"]), 2)

        self.assertEqual(previewed["subject"]["view"], "patch")
        self.assertEqual(previewed["subject"]["base_tree"], self.baseline)
        export = {check["verifier"]: check for check in previewed["checks"]}["export"]
        self.assertEqual(export["decision"], "run_required")
        handoff = {case["case"]: case for case in export["case_handoff"]}
        self.assertEqual(handoff["populated"]["disposition"], "reused")
        self.assertEqual(handoff["populated"]["attempt_id"], exported)
        self.assertEqual(handoff["empty"]["disposition"], "current_receipt_required")
        roles = {item["role"]: item for item in previewed["subject"]["artifacts"]}
        self.assertEqual(roles["patch"]["digest"], previewed["subject"]["patch"])
        self.assertEqual(self.show(roles["patch"]["digest"])["content"], patch)
        self.assertEqual(self.preview("--subject", changed)["checks"][0]["case_handoff"], export["case_handoff"])


if __name__ == "__main__":
    unittest.main()
