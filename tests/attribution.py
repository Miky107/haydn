import json
import os
from pathlib import Path
import tempfile
import unittest

from conformance import Fixture, opening, request, schema_errors


VERIFIER = """set -eu
printf 'TAP version 13\\n1..2\\n'
if test "$(head -n 1 "${HAYDN_INPUT:-src/data.csv}")" = 'id,total'; then
    printf 'ok 1 - header\\n'
else
    printf 'not ok 1 - header\\n'
fi
printf 'not ok 2 - footer\\n'
exit 1
"""
POLICY = (
    'schema_version = 1\n[[verifications]]\nid = "export"\nstage = "verify"\n'
    'argv = ["/bin/sh", "verify.sh"]\ncriterion = "CONTRIBUTING.md"\n'
    '[verifications.case_report]\nformat = "tap13"\n'
    'required_cases = ["header", "footer"]\nverifier_inputs = ["verify.sh"]\n'
)


class AttributionTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-attribution-")
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)
        self.fixture = Fixture(self.folder)
        self.baseline = self.fixture.tree({
            ".haydn.toml": POLICY,
            "CONTRIBUTING.md": "Verify the export header with verify.sh.\n",
            "verify.sh": VERIFIER,
            "src/data.csv": "id,total\n",
        })
        setup = opening(self.baseline)
        setup["input"]["scope"] = []
        self.run = self.fixture.request(setup)["run_id"]

    def report(self, *argv):
        return json.loads(self.fixture.cli(*argv).stdout)

    def checked(self, name, output):
        schema = json.loads(self.fixture.cli("schema", name).stdout)
        self.assertEqual(schema_errors(output, schema), [], name)
        self.assertNotEqual(schema_errors({}, schema), [], name)
        return output

    def revision(self):
        return self.fixture.request(request("inspect", run_id=self.run))["revision"]

    def cases(self, *argv):
        return self.checked("cases-output", self.report(
            "cases", "--store", self.fixture.store, "--run", self.run, *argv,
        ))

    def attribute(self, case, *argv):
        return self.checked("attribute-output", self.report(
            "attribute", "--store", self.fixture.store, "--run", self.run, "--case", case, *argv,
        ))

    def keep_argv(self, attempt, content, *argv, case="header", kind="concrete"):
        path = self.folder / "input.bin"
        path.write_bytes(content)
        return ("keep-input", "--store", self.fixture.store, "--run", self.run,
                "--revision", self.revision(), "--attempt", attempt, "--case", case,
                "--input", path, "--kind", kind, "--generator", "hypothesis", *argv)

    def keep(self, *argv, **options):
        return self.checked("keep-input-output", self.report(*self.keep_argv(*argv, **options)))

    def refused(self, argv, text):
        result = self.fixture.cli(*argv, check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(text, result.stderr)

    def verify(self, runner, tree, replay=None):
        selection = {"kind": "reserve", "verifier": "export", "subject": tree}
        if replay:
            selection["input"] = replay
        reserved = self.fixture.request(request(
            "submit", run_id=self.run, expected_revision=self.revision(), input=selection,
        ))
        attempt = reserved["attempt_id"]
        self.assertEqual(self.fixture.approve(self.run, attempt, runner)["disposition"], "approved")
        launched = self.fixture.request(request("launch", run_id=self.run, attempt_id=attempt), runner)
        self.assertEqual(launched["disposition"], "launch_claimed")
        return attempt

    def test_cases_without_attempts_report_no_observation(self):
        history = self.cases()
        self.assertEqual(
            [(case["verifier"], case["case"], case["observations"]) for case in history["cases"]],
            [("export", "footer", []), ("export", "header", [])],
        )
        self.assertEqual([case["case"] for case in self.cases("--case", "header")["cases"]], ["header"])
        attributed = self.attribute("header")
        self.assertEqual((attributed["verdict"], attributed["needed"]),
                         ("no_candidate_observation", "observe_candidate"))
        self.assertEqual(self.attribute("unnamed")["verdict"], "no_case_visibility")
        self.refused(
            ("attribute", "--store", self.fixture.store, "--run", self.run, "--case", "header",
             "--candidate", self.baseline),
            "baseline",
        )
        self.refused(self.keep_argv("missing", b"x"), "attempt does not exist")

    @unittest.skipUnless(os.environ.get("HAYDN_TEST_RUNNER"), "requires a local Docker runner")
    def test_attribution_needs_matched_repeats_and_keeps_failing_inputs(self):
        runner = json.loads(os.environ["HAYDN_TEST_RUNNER"])
        candidate = self.fixture.tree({"src/data.csv": "total,id\n"})
        passed = self.verify(runner, self.baseline)
        failed = self.verify(runner, candidate)

        attributed = self.attribute("header")
        self.assertEqual(attributed["candidate"], candidate)
        self.assertEqual((attributed["verdict"], attributed["needed"]), ("divergent_pair", "repeat_both"))
        self.assertTrue(attributed["candidate_violation_observed"])
        self.assertEqual(self.attribute("footer")["verdict"], "existing_failure_mode")

        self.refused(self.keep_argv(passed, b"id,total\n"), "did not report case header failed")
        kept = self.keep(failed, b"total,id\n")
        self.assertFalse(kept["replayed"])
        digest = kept["input"]["digest"]
        self.assertEqual(kept["input"]["subject"], candidate)
        self.assertEqual(kept["input"]["kind"], "concrete")
        hex_digest = digest.removeprefix("sha256:")
        payload = Path(f"{self.fixture.store}.artifacts") / "sha256" / hex_digest[:2] / hex_digest
        self.assertEqual(payload.read_bytes(), b"total,id\n")
        shown = self.checked("artifact-show-output", self.report(
            "artifact", "show", "--store", self.fixture.store, "--digest", digest,
        ))
        self.assertEqual(shown["references"], [{
            "run_id": self.run, "role": "failing_input", "attempt_id": failed, "digest": digest,
        }])
        replayed = self.keep(failed, b"total,id\n")
        self.assertTrue(replayed["replayed"])
        self.assertEqual(replayed["revision"], kept["revision"])
        self.refused(self.keep_argv(failed, b"total,id\n", kind="seed"), "different description")
        self.refused(
            self.keep_argv(failed, b"t\n", "--minimized-from", "sha256:" + "0" * 64),
            "minimized-from",
        )
        minimized = self.keep(failed, b"t\n", "--minimized-from", digest)
        self.assertEqual(minimized["input"]["minimized_from"], digest)
        seed = self.keep(failed, b"seed 7\n", kind="seed")["input"]

        self.verify(runner, self.baseline)
        self.verify(runner, candidate)
        attributed = self.attribute("header")
        self.assertEqual((attributed["verdict"], attributed["needed"]), ("regression_observed", "none"))
        self.assertEqual(attributed["baseline_matched"], {"passed": 2, "failed": 0})
        self.assertEqual(attributed["candidate_matched"], {"passed": 0, "failed": 2})

        [header] = self.cases("--case", "header")["cases"]
        self.assertEqual(
            [(seen["role"], seen["result"]) for seen in header["observations"]],
            [("baseline", "passed"), ("candidate", "failed")] * 2,
        )
        qualified = {kept["digest"]: kept["replay_qualified"] for kept in header["kept_inputs"]}
        self.assertEqual(qualified, {digest: True, minimized["input"]["digest"]: True, seed["digest"]: True})

        edited = self.fixture.tree({"verify.sh": VERIFIER + "# Edited verifier\n"})
        self.verify(runner, edited)
        attributed = self.attribute("header", "--candidate", edited)
        self.assertEqual((attributed["verdict"], attributed["needed"]),
                         ("conditions_unmatched", "observe_baseline"))
        self.assertEqual(attributed["differences"], [{"aspect": "verifier_inputs", "paths": ["verify.sh"]}])
        [header] = self.cases("--case", "header")["cases"]
        qualified = {kept["digest"]: kept["replay_qualified"] for kept in header["kept_inputs"]}
        self.assertFalse(qualified[seed["digest"]])
        self.assertTrue(qualified[digest])

        reduced = minimized["input"]["digest"]
        replay = self.verify(runner, candidate, reduced)
        widened = self.keep(failed, b"id,total\n", "--minimized-from", digest)["input"]["digest"]
        self.verify(runner, candidate, widened)
        [header] = self.cases("--case", "header")["cases"]
        views = {kept["digest"]: kept for kept in header["kept_inputs"]}
        self.assertEqual((views[reduced]["reproduction"], views[reduced]["replays"]),
                         ("reproduced", [replay]))
        self.assertEqual(views[widened]["reproduction"], "not_reproduced")
        self.assertEqual(views[digest]["reproduction"], "unverified")
        self.assertEqual(len(header["observations"]), 5)


if __name__ == "__main__":
    unittest.main()
