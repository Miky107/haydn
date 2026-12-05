"""The runner receives the candidate tree as Git stores it (DevX): a tree whose
names a file system would fold together (a name in NFC and in NFD, letters that
differ in case) runs in the container as it is, because the tree is streamed
into the container and never written to the host.

Needs a container runner (HAYDN_TEST_RUNNER, as for the other suites) and is
skipped without one.
"""

import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import unicodedata
import unittest

from conformance import BINARY, Fixture, opening, request

NAME = "ETH Zürich.svg"
RULE = "Run /bin/sh verify.sh to count the files that carry the institution's name.\n"
POLICY = (
    'schema_version = 1\n[[verifications]]\nid = "names"\nstage = "verify"\n'
    'argv = ["/bin/sh", "verify.sh"]\ncriterion = "CONTRIBUTING.md"\n'
)


def verifier(count):
    return f"set -eu\nls -1 logos | grep -c '^ETH Z'\ntest \"$(ls -1 logos | grep -c '^ETH Z')\" = {count}\n"


@unittest.skipUnless(os.environ.get("HAYDN_TEST_RUNNER"), "requires a local Docker runner")
class RunnerStreamTests(unittest.TestCase):
    def setUp(self):
        self.runner = json.loads(os.environ["HAYDN_TEST_RUNNER"])
        folder = tempfile.TemporaryDirectory(dir=Path.home())
        self.addCleanup(folder.cleanup)
        self.fixture = Fixture(folder.name)

    def stored(self, path, content):
        """Put a file in the index under exactly `path`, without a working-tree file."""
        blob = subprocess.run(
            ["/usr/bin/git", "-C", self.fixture.repo, "hash-object", "-w", "--stdin"],
            input=content, text=True, capture_output=True, check=True).stdout.strip()
        # Git on macOS folds the spelling of a path unless told not to.
        self.fixture.git("-c", "core.precomposeunicode=false", "update-index", "--add",
                         "--cacheinfo", f"100644,{blob},{path}")

    def run_verifier(self, tree):
        fixture = self.fixture
        run = fixture.request(opening(tree))["run_id"]
        revision = fixture.request(request("inspect", run_id=run))["revision"]
        reserved = fixture.request(request("submit", run_id=run, expected_revision=revision, input={
            "kind": "reserve", "verifier": "names", "subject": tree}))
        self.assertEqual(reserved["disposition"], "reserved", reserved)
        attempt = reserved["attempt_id"]
        self.assertEqual(fixture.approve(run, attempt, self.runner)["disposition"], "approved")
        claimed = fixture.request(request("launch", run_id=run, attempt_id=attempt), self.runner)
        self.assertEqual(claimed["disposition"], "launch_claimed", claimed)
        return fixture.request(request("inspect", run_id=run))["attempts"][-1]["receipt"]

    def test_one_name_in_nfc_and_in_nfd_is_two_files_in_the_container(self):
        nfc, nfd = (unicodedata.normalize(form, NAME) for form in ("NFC", "NFD"))
        self.assertNotEqual(nfc, nfd)
        self.stored(f"logos/{nfc}", "<svg>nfc</svg>\n")
        self.stored(f"logos/{nfd}", "<svg>nfd</svg>\n")
        tree = self.fixture.tree({
            "CONTRIBUTING.md": RULE, ".haydn.toml": POLICY, "verify.sh": verifier(2)})
        receipt = self.run_verifier(tree)
        self.assertEqual(receipt.get("stdout", {}).get("text"), "2\n", receipt)
        self.assertEqual(receipt["exit_code"], 0, receipt)

    def test_names_that_differ_only_in_case_are_two_files_in_the_container(self):
        self.stored("logos/ETH Zurich.svg", "<svg>upper</svg>\n")
        self.stored("logos/ETH ZURICH.svg", "<svg>lower</svg>\n")
        tree = self.fixture.tree({
            "CONTRIBUTING.md": RULE, ".haydn.toml": POLICY, "verify.sh": verifier(2)})
        receipt = self.run_verifier(tree)
        self.assertEqual(receipt.get("stdout", {}).get("text"), "2\n", receipt)
        self.assertEqual(receipt["exit_code"], 0, receipt)


class OneOwnerTests(unittest.TestCase):
    """The archive is the one way a tree reaches a container: the OCI adapter
    has no second path that bind-mounts a directory the host materialized."""

    def test_the_oci_adapter_mounts_a_tree_only_as_a_volume(self):
        source = (Path(__file__).resolve().parent.parent
                  / "crates/haydn-adapters-oci/src/lib.rs").read_text(encoding="utf-8")
        production = source.split("#[cfg(test)]")[0]
        mounts = re.findall(r"type=(\w+),[^\"]*target=/repo", production)
        self.assertEqual(mounts, ["volume", "volume"], mounts)
        self.assertNotIn("run_session", production)


if __name__ == "__main__":
    unittest.main()
