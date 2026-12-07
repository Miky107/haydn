import json
import os
from pathlib import Path
import socket
import subprocess
import tempfile
import unittest

from conformance import Fixture, docker_argv, opening, request, schema_errors


VERIFY = {"id": "check", "stage": "verify", "argv": ["/bin/sh", "verify.sh"], "criterion": "CONTRIBUTING.md"}
FILES = {
    "CONTRIBUTING.md": "CSV verification uses /bin/sh verify.sh.\n",
    "verify.sh": "printf 'exported\\n'\nprintf 'warning\\n' >&2\n",
}


class ArtifactTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-artifacts-")
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)
        self.fixture = Fixture(self.folder)
        self.baseline = self.fixture.tree(FILES)
        self.opened = opening(self.baseline)
        self.run = self.fixture.request(self.opened)["run_id"]

    def report(self, *argv):
        return json.loads(self.fixture.cli(*argv).stdout)

    def checked(self, name, output):
        schema = json.loads(self.fixture.cli("schema", name).stdout)
        self.assertEqual(schema_errors(output, schema), [], name)
        self.assertNotEqual(schema_errors({}, schema), [], name)
        return output

    def state(self):
        return self.fixture.request(request("inspect", run_id=self.run))

    def archive_argv(self, *runtime):
        return ("run", "archive", "--store", self.fixture.store, "--run", self.run, *runtime)

    def archive(self, *runtime):
        return self.checked("run-archive-output", self.fixture.confirm(self.archive_argv(*runtime), "archive"))

    def show(self, digest):
        return self.checked("artifact-show-output", self.report(
            "artifact", "show", "--store", self.fixture.store, "--digest", digest,
        ))

    def payload(self, digest):
        hex_digest = digest.removeprefix("sha256:")
        return Path(f"{self.fixture.store}.artifacts") / "sha256" / hex_digest[:2] / hex_digest

    def propose(self):
        reserved = self.fixture.request(request(
            "submit", run_id=self.run, expected_revision=self.state()["revision"],
            input={"kind": "propose", "source": "CONTRIBUTING.md", "subject": self.baseline, "binding": VERIFY},
        ))
        return reserved["attempt_id"]

    def refused(self, argv, text):
        result = self.fixture.cli(*argv, check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(text, result.stderr)

    def test_an_archived_run_is_read_only_and_its_record_is_retained(self):
        asked = self.fixture.cli(*self.archive_argv(), check=False)
        self.assertNotEqual(asked.returncode, 0)
        self.assertRegex(asked.stderr, r"Request ap-[0-9a-f]{8}")
        before = self.state()
        archived = self.archive()
        self.assertEqual(archived["run_id"], self.run)
        self.assertEqual(int(archived["archived_revision"]), int(before["revision"]) + 1)
        self.assertEqual(archived["cleanups"], [])
        [record] = archived["artifacts"]
        self.assertEqual((record["role"], record["media_type"]), ("run_record", "application/json"))

        shown = self.show(record["digest"])
        self.assertEqual(shown["availability"], "available")
        self.assertEqual(str(json.loads(shown["content"])["revision"]), before["revision"])
        self.assertEqual(shown["references"], [{"run_id": self.run, "role": "run_record",
                                                "digest": record["digest"]}])
        payload = self.payload(record["digest"])
        self.assertEqual(payload.stat().st_mode & 0o777, 0o600)
        self.assertEqual(payload.parent.parent.parent.stat().st_mode & 0o777, 0o700)

        listed = self.report("runs", "list", "--store", self.fixture.store, "--status", "archived")
        self.assertEqual([item["run_id"] for item in listed["runs"]], [self.run])
        status = self.report("status", "--store", self.fixture.store, "--run", self.run)
        self.assertEqual((status["status"], status["next_action"]["action"]), ("archived", "archived"))
        continued = self.report("continue", "--store", self.fixture.store, "--run", self.run, "--request-id", "c",
                                "--max-transitions", "3")
        self.assertEqual((continued["stop"]["reason"], continued["transitions"]), ("archived", []))
        late = self.fixture.cli("coordinator", "--store", self.fixture.store, check=False, payload=json.dumps(
            request("submit", run_id=self.run, expected_revision=self.state()["revision"],
                    input={"kind": "reserve", "subject": self.baseline, "verifier": "missing"})))
        self.assertNotEqual(late.returncode, 0)
        self.assertIn("read-only", late.stderr)
        with self.assertRaisesRegex(RuntimeError, "was archived at revision"):
            self.fixture.confirm(self.archive_argv(), "archive")

        payload.write_bytes(b"tampered")
        corrupt = self.show(record["digest"])
        self.assertEqual(corrupt["availability"], "corrupt")
        self.assertNotIn("content", corrupt)
        payload.unlink()
        self.assertEqual(self.show(record["digest"])["availability"], "missing")
        self.refused(("artifact", "show", "--store", self.fixture.store, "--digest", "sha256:" + "0" * 64),
                     "not catalogued")
        self.refused(("artifact", "show", "--store", self.fixture.store, "--digest", "../escape"), "sha256")

    def test_an_unsettled_attempt_blocks_the_archive(self):
        attempt = self.propose()
        with socket.socket(socket.AF_UNIX) as runner_socket:
            runner_socket.bind(str(self.folder / "runner.sock"))
            runtime = ("--container-client", "/bin/sh", "--container-socket", str(self.folder / "runner.sock"))
            self.fixture.approve(self.run, attempt, (*runtime, "--runner-image", "sha256:" + "0" * 64))
            with self.assertRaisesRegex(RuntimeError, "has not settled"):
                self.fixture.confirm(self.archive_argv(*runtime), "archive")
        self.assertEqual(self.report("runs", "list", "--store", self.fixture.store, "--status", "archived")["runs"],
                         [])

    def prune(self, at):
        return self.checked("artifact-prune-output", json.loads(self.fixture.cli(
            "artifact", "prune", "--store", self.fixture.store, env={"HAYDN_TEST_CLOCK": str(at)},
        ).stdout))

    def test_retention_reclaims_the_archived_record_and_retires_its_requests(self):
        archived_ms, day = 1_000, 24 * 60 * 60 * 1000
        archived = self.checked("run-archive-output", self.fixture.confirm(
            self.archive_argv(), "archive", env={**os.environ, "HAYDN_TEST_CLOCK": str(archived_ms)}))
        [record] = archived["artifacts"]
        self.assertEqual(self.prune(archived_ms + 30 * day - 1),
                         {"schema_version": 1, "pruned_ms": archived_ms + 30 * day - 1,
                          "expired": [], "retired_requests": []})

        pruned = self.prune(archived_ms + 30 * day)
        self.assertEqual(pruned["expired"], [{"digest": record["digest"],
                                              "expired_ms": archived_ms + 30 * day,
                                              "retention_ms": 30 * day}])
        self.assertIn({"request_id": self.opened["request_id"], "run_id": self.run,
                       "retired_ms": archived_ms + 30 * day}, pruned["retired_requests"])
        self.assertFalse(self.payload(record["digest"]).exists())
        shown = self.show(record["digest"])
        self.assertEqual((shown["availability"], shown["expired_ms"]), ("expired", archived_ms + 30 * day))
        self.refused(("request", "show", "--store", self.fixture.store,
                      "--request-id", self.opened["request_id"]), "retired with archived run")
        replayed = self.fixture.request(self.opened)
        self.assertIn("retired with archived run", json.dumps(replayed))
        self.assertEqual(self.prune(archived_ms + 60 * day)["expired"], [])

    @unittest.skipUnless(os.environ.get("HAYDN_TEST_RUNNER"), "requires a local Docker runner")
    def test_recovery_discharges_the_cleanup_and_archive_keeps_a_replacement(self):
        runner = json.loads(os.environ["HAYDN_TEST_RUNNER"])
        docker = docker_argv(runner)
        attempt = self.propose()
        self.fixture.approve(self.run, attempt, runner)
        self.fixture.request(request("launch", run_id=self.run, attempt_id=attempt), runner)
        receipt = self.state()["attempts"][-1]["receipt"]
        self.assertEqual(receipt["outcome"], "command_succeeded")
        status = self.report("status", "--store", self.fixture.store, "--run", self.run)
        self.assertNotIn("undischarged_cleanups", status)

        replacement = subprocess.check_output([
            *docker, "container", "create", "--name", f"haydn-{attempt}",
            "--label", f"org.haydn.attempt={attempt}", runner[-1], "/bin/true",
        ], text=True, timeout=30).strip()
        try:
            archived = self.archive()
            [cleanup] = archived["cleanups"]
            self.assertEqual(cleanup["attempt_id"], attempt)
            self.assertEqual(cleanup["resource"], receipt["provider_execution_id"])
            self.assertEqual(cleanup["disposition"], "removed")
            self.assertNotIn("preserved", cleanup)
            self.assertFalse(Path(cleanup["snapshot"]).exists())
            self.assertEqual(cleanup["policy"], "remove_owned")
            self.assertEqual(subprocess.run([*docker, "container", "inspect", replacement],
                                            capture_output=True, timeout=10).returncode, 0)
        finally:
            subprocess.run([*docker, "container", "rm", "--force", replacement], capture_output=True, timeout=10)

        outputs = {item["role"]: item for item in archived["artifacts"] if item.get("attempt_id") == attempt}
        self.assertEqual(self.show(outputs["stdout"]["digest"])["content"], receipt["stdout"]["text"])
        stderr = self.show(outputs["stderr"]["digest"])
        self.assertEqual(stderr["content"], "warning\n")
        self.assertEqual(stderr["producer"], receipt["source"])


if __name__ == "__main__":
    unittest.main()
