"""Portable receipts: export from a run, verify in a fresh clone with no store.

A receipt carries its own digests, so a clone of the repository is enough to
check it; edits to the receipt, a clone that lacks the cited trees, and a
candidate that is no longer current each yield their own verdict.
"""

import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
import uuid

from conformance import Fixture, opening, request, schema_errors

TARGET = "refs/haydn-test/target"
POLICY = (
    "schema_version = 1\n"
    f'[delivery]\ntarget_ref = "{TARGET}"\nrequired_verifiers = ["check"]\nindependent_review = false\n'
    '[[verifications]]\nid = "check"\nstage = "verify"\n'
    'argv = ["/bin/sh", "verify.sh"]\ncriterion = "CONTRIBUTING.md"\n'
    '[verifications.case_report]\nformat = "tap13"\n'
    'required_cases = ["exported"]\nverifier_inputs = ["verify.sh"]\n'
)
REPORT = "TAP version 13\n1..1\nok 1 - exported\n"
EXIT_ONLY = (
    "schema_version = 1\n"
    f'[delivery]\ntarget_ref = "{TARGET}"\nrequired_verifiers = ["check"]\nindependent_review = false\n'
    '[[verifications]]\nid = "check"\nstage = "verify"\n'
    'argv = ["/bin/sh", "verify.sh"]\ncriterion = "CONTRIBUTING.md"\n'
    '[verifications.resources]\nmemory_mib = 512\nprocesses = 128\nwork_mib = 64\n'
)
PERSON = "Fixture <fixture@example.invalid> 0 +0000"
# Hides any docker or podman client on the developer's PATH.
NO_CONTAINERS = {**os.environ, "PATH": "/usr/bin:/bin"}


def commit(repo, tree, *parents):
    header = "".join(f"parent {parent}\n" for parent in parents)
    body = f"tree {tree}\n{header}author {PERSON}\ncommitter {PERSON}\n\nfixture\n"
    return subprocess.check_output(
        ["/usr/bin/git", "-C", repo, "hash-object", "-t", "commit", "-w", "--stdin"],
        input=body, text=True,
    ).strip()


class ReceiptTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-receipts-")
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)
        self.fixture = Fixture(self.folder)
        self.baseline = self.fixture.tree({
            ".haydn.toml": POLICY,
            "CONTRIBUTING.md": "Run /bin/sh verify.sh before delivery.\n",
            "verify.sh": "printf 'TAP version 13\\n1..1\\nok 1 - exported\\n'\nprintf 'warning\\n' >&2\n",
            "src/export.csv": "id,total\n",
        })
        self.fixture.git("update-ref", TARGET, self.baseline)
        self.candidate = self.fixture.tree({"src/export.csv": "id,total\n1,3\n"})
        base = commit(self.fixture.repo, self.baseline)
        self.fixture.git("update-ref", "refs/heads/main", commit(self.fixture.repo, self.candidate, base))
        self.fixture.git("symbolic-ref", "HEAD", "refs/heads/main")
        self.run = self.fixture.request(opening(self.baseline))["run_id"]

    def checked(self, name, output):
        schema = json.loads(self.fixture.cli("schema", name).stdout)
        self.assertEqual(schema_errors(output, schema), [], name)
        self.assertNotEqual(schema_errors({}, schema), [], name)
        return output

    def inspect(self):
        return self.fixture.request(request("inspect", run_id=self.run))

    def export(self, *selection):
        result = self.fixture.cli("receipt", "export", "--store", self.fixture.store, "--run", self.run, *selection)
        receipt = self.checked("receipt-export-output", json.loads(result.stdout))
        self.checked("receipt", receipt)
        return result.stdout

    def verify(self, text, repo, *key):
        path = self.folder / f"{uuid.uuid4()}.json"
        path.write_text(text, encoding="utf-8")
        result = self.fixture.cli("receipt", "verify", path, "--repo", repo, *key)
        return self.checked("receipt-verify-output", json.loads(result.stdout))

    def clone(self, name):
        clone = self.folder / name
        subprocess.check_call(["/usr/bin/git", "clone", "-q", f"file://{self.fixture.repo}", clone])
        return clone

    def test_verification_needs_a_receipt_and_a_settled_attempt(self):
        reserved = self.fixture.request(request(
            "submit", run_id=self.run, expected_revision=self.inspect()["revision"],
            input={"kind": "reserve", "verifier": "check", "subject": self.candidate},
        ))
        self.assertEqual(reserved["disposition"], "reserved", reserved)
        refused = self.fixture.cli("receipt", "export", "--store", self.fixture.store, "--run", self.run,
                                   "--attempt", "1", check=False)
        self.assertNotEqual(refused.returncode, 0)
        self.assertIn("has not settled", refused.stderr)
        refused = self.fixture.cli("receipt", "export", "--store", self.fixture.store, "--run", self.run,
                                   "--delivery", check=False)
        self.assertIn("no delivery", refused.stderr)

        clone = self.clone("clone")
        for text in ("not json", json.dumps({"format": "other", "schema_version": 1})):
            report = self.verify(text, clone)
            self.assertEqual(report["verdict"], "unverifiable", report)
        missing = self.fixture.cli("receipt", "verify", self.folder / "absent.json", check=False)
        self.assertNotEqual(missing.returncode, 0)

    @unittest.skipUnless(os.environ.get("HAYDN_TEST_RUNNER"), "requires a local Docker runner")
    def test_a_receipt_verifies_in_a_fresh_clone_and_detects_tampering(self):
        runner = json.loads(os.environ["HAYDN_TEST_RUNNER"])
        reserved = self.fixture.request(request(
            "submit", run_id=self.run, expected_revision=self.inspect()["revision"],
            input={"kind": "reserve", "verifier": "check", "subject": self.candidate},
            request_id="reserve-request",
        ))
        attempt = reserved["attempt_id"]
        self.fixture.approve(self.run, attempt, runner)
        self.fixture.request(request("launch", run_id=self.run, attempt_id=attempt,
                                     request_id="launch-request"), runner)
        self.assertEqual(self.inspect()["attempts"][-1]["receipt"]["outcome"], "command_succeeded")

        text = self.export("--attempt", attempt)
        self.assertEqual(text, self.export(), "the export is reproducible")
        self.assertEqual(text, self.export("--attempt", "1"))
        receipt = json.loads(text)
        self.assertEqual(text, json.dumps(receipt, sort_keys=True, separators=(",", ":"),
                                          ensure_ascii=False) + "\n")
        body = receipt["body"]
        self.assertEqual(body["kind"], "verification")
        self.assertEqual(body["run"]["run_id"], self.run)
        section = body["attempt"]
        self.assertEqual((section["attempt_id"], section["candidate_tree"], section["base_tree"]),
                         (attempt, self.candidate, self.baseline))
        self.assertEqual((section["request_id"], section["launch_request_id"]),
                         ("reserve-request", "launch-request"))
        self.assertEqual((section["outcome"], section["exit_code"]), ("command_succeeded", 0))
        self.assertEqual(section["verifier"]["argv"], ["/bin/sh", "verify.sh"])
        self.assertEqual(section["runner"]["approved"], f"{section['runner']['runtime']}:{section['runner']['image']}")
        self.assertEqual(section["isolation"], "container")
        self.assertEqual({output["stream"]: output["text"] for output in section["outputs"]},
                         {"stdout": REPORT, "stderr": "warning\n"})
        times = section["times"]
        self.assertTrue(times["reserved_ms"] <= times["approved_ms"] <= times["launched_ms"] <= times["settled_ms"])

        clone = self.clone("clone")
        valid = self.verify(text, clone)
        self.assertEqual((valid["verdict"], valid["reasons"]), ("valid", []))
        self.assertEqual(valid["digest"], receipt["digest"])
        self.assertEqual(valid["isolation"], "container")

        edited = json.loads(text)
        edited["body"]["attempt"]["exit_code"] = 1
        self.assertEqual(self.verify(json.dumps(edited), clone)["verdict"], "tampered")
        edited = json.loads(text)
        edited["body"]["attempt"]["outputs"][0]["text"] = "forged\n"
        tampered = self.verify(json.dumps(edited), clone)
        self.assertEqual(tampered["verdict"], "tampered")
        self.assertTrue(any("output" in reason["detail"] for reason in tampered["reasons"]), tampered)

        empty = self.folder / "empty"
        empty.mkdir()
        subprocess.check_call(["/usr/bin/git", "-C", empty, "init", "-q"])
        self.assertEqual(self.verify(text, empty)["verdict"], "unverifiable")

        # Delivery: the receipt cites the attempt that verified the delivered tree.
        delivered = self.fixture.confirm(
            ("deliver", "--store", self.fixture.store, "--run", self.run, "--subject", self.candidate,
             "--request-id", "deliver-request"), "deliver")
        self.assertEqual(delivered["disposition"], "local_delivery_recorded", delivered)
        key = ("--fake-signing-key", "test-key")
        signed = self.export("--delivery", *key)
        delivery = json.loads(signed)
        self.assertEqual(delivery["body"]["kind"], "delivery")
        self.assertEqual(delivery["body"]["delivery"]["request_id"], "deliver-request")
        self.assertEqual(delivery["body"]["delivery"]["verifier_attempts"],
                         [{"verifier": "check", "attempt_id": attempt, "case_detail": "cases"}])
        self.assertEqual([item["attempt_id"] for item in delivery["body"]["attempts"]], [attempt])
        self.assertTrue(delivery["signature"]["signer"].startswith("fake:"))

        self.assertEqual(self.verify(signed, clone, *key)["verdict"], "valid")
        wrong = self.verify(signed, clone, "--fake-signing-key", "other-key")
        self.assertEqual((wrong["verdict"], wrong["signature"]), ("invalid_signature", "invalid"), wrong)
        unchecked = self.verify(signed, clone)
        self.assertEqual(unchecked["verdict"], "valid")
        self.assertIn("not checked", unchecked["reasons"][0]["detail"])
        self.assertEqual(self.verify(text, clone, *key)["verdict"], "unverifiable")

        # A new commit in the clone leaves the receipt intact but its subject stale.
        (clone / "src" / "export.csv").write_text("id,total\n1,4\n", encoding="utf-8")
        subprocess.check_call(["/usr/bin/git", "-C", clone, "add", "src/export.csv"])
        tree = subprocess.check_output(["/usr/bin/git", "-C", clone, "write-tree"], text=True).strip()
        head = subprocess.check_output(["/usr/bin/git", "-C", clone, "rev-parse", "HEAD"], text=True).strip()
        subprocess.check_call(["/usr/bin/git", "-C", clone, "update-ref", "HEAD", commit(clone, tree, head)])
        stale = self.verify(signed, clone, *key)
        self.assertEqual(stale["verdict"], "stale_subject", stale)


    def test_a_host_process_receipt_exports_the_controls_it_ran_under(self):
        reserved = self.fixture.request(request(
            "submit", run_id=self.run, expected_revision=self.inspect()["revision"],
            input={"kind": "reserve", "verifier": "check", "subject": self.candidate},
        ))
        attempt = reserved["attempt_id"]
        self.fixture.confirm(
            ("approve", "--store", self.fixture.store, "--run", self.run, "--attempt", attempt),
            "approve", env=NO_CONTAINERS)
        launched = json.loads(self.fixture.cli(
            "coordinator", "--store", self.fixture.store, "--runtime", "process",
            payload=json.dumps(request("launch", run_id=self.run, attempt_id=attempt)),
            env=NO_CONTAINERS,
        ).stdout)
        self.assertEqual(launched["disposition"], "launch_claimed", launched)
        self.assertEqual(self.inspect()["attempts"][-1]["receipt"]["outcome"], "command_succeeded")

        text = self.export("--attempt", "1")
        section = json.loads(text)["body"]["attempt"]
        self.assertEqual(section["isolation"], "process")
        controls = {control["control"]: control for control in section["enforcement"]["controls"]}
        self.assertEqual(list(controls), ["cpu_time", "memory", "open_files", "processes", "network"])
        self.assertNotIn("limits", section)
        for control in controls.values():
            self.assertEqual(control["detail"].startswith("not enforced"), not control["enforced"])
        clone = self.clone("clone")
        self.assertEqual(self.verify(text, clone)["verdict"], "valid")
        edited = json.loads(text)
        control = edited["body"]["attempt"]["enforcement"]["controls"][-1]
        control["enforced"] = not control["enforced"]
        self.assertEqual(self.verify(json.dumps(edited), clone)["verdict"], "tampered")

    @unittest.skipUnless(os.environ.get("HAYDN_TEST_RUNNER"), "requires a local Docker runner")
    def test_an_exit_only_verifier_delivers_and_records_its_limits(self):
        runner = json.loads(os.environ["HAYDN_TEST_RUNNER"])
        baseline = self.fixture.tree({
            ".haydn.toml": EXIT_ONLY,
            "CONTRIBUTING.md": "Run /bin/sh verify.sh before delivery.\n",
            "verify.sh": "touch /work/probe && rm /work/probe\n",
        })
        self.fixture.git("update-ref", TARGET, baseline)
        candidate = self.fixture.tree({"src/notes.txt": "exit only\n"})
        base = commit(self.fixture.repo, baseline)
        self.fixture.git("update-ref", "refs/heads/main", commit(self.fixture.repo, candidate, base))
        self.run = self.fixture.request(opening(baseline))["run_id"]
        reserved = self.fixture.request(request(
            "submit", run_id=self.run, expected_revision=self.inspect()["revision"],
            input={"kind": "reserve", "verifier": "check", "subject": candidate},
        ))
        attempt = reserved["attempt_id"]
        self.fixture.approve(self.run, attempt, runner)
        self.fixture.request(request("launch", run_id=self.run, attempt_id=attempt), runner)
        self.assertEqual(self.inspect()["attempts"][-1]["receipt"]["outcome"], "command_succeeded")
        delivered = self.fixture.confirm(
            ("deliver", "--store", self.fixture.store, "--run", self.run, "--subject", candidate,
             "--request-id", "deliver-request"), "deliver")
        self.assertEqual(delivered["disposition"], "local_delivery_recorded", delivered)

        text = self.export("--delivery")
        body = json.loads(text)["body"]
        self.assertEqual(body["delivery"]["verifier_attempts"],
                         [{"verifier": "check", "attempt_id": attempt, "case_detail": "none"}])
        self.assertEqual(body["attempts"][0]["limits"],
                         {"memory_mib": 512, "processes": 128, "tmp_mib": 64, "work_mib": 64})
        clone = self.clone("clone")
        self.assertEqual(self.verify(text, clone)["verdict"], "valid")
        edited = json.loads(text)
        edited["body"]["attempts"][0]["limits"]["memory_mib"] = 1 << 20
        self.assertEqual(self.verify(json.dumps(edited), clone)["verdict"], "tampered")


if __name__ == "__main__":
    unittest.main()
