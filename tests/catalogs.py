import json
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

from conformance import Fixture, schema_errors


INDEX = """schema_version = 1
name = "team"
description = "Team extensions."
presets = [{ name = "service", version = "2.0.0", path = "presets/service.toml" }]
extensions = [
  { name = "review", version = "0.1.0", path = "review" },
  { name = "audit", version = "0.1.0", path = "audit" },
]
"""

PRESET = """schema_version = 1
name = "service"
version = "2.0.0"
"""


def extension(name, verifier):
    return (
        f'schema_version = 1\nid = "{name}"\nversion = "0.1.0"\n\n'
        f'[[skills]]\nname = "{name}-guide"\nkind = "playbook"\npath = "guide.md"\n\n'
        f'[[verifications]]\nid = "{verifier}"\nstage = "verify"\n'
        f'argv = ["make", "{verifier}"]\ncriterion = "Cargo.toml"\n'
    )


def catalog_files(prefix="", audit="audit"):
    return {
        f"{prefix}catalog.toml": INDEX,
        f"{prefix}presets/service.toml": PRESET,
        f"{prefix}review/extension.toml": extension("review", "review-lint"),
        f"{prefix}review/guide.md": "Read the diff twice.\n",
        f"{prefix}audit/extension.toml": extension("audit", audit),
        f"{prefix}audit/guide.md": "List what changed.\n",
    }


POLICY = """schema_version = 1
preset = { name = "rust-cli", version = "1.0.0" }
extensions = [
  { id = "review", version = "0.1.0", catalog = "catalog" },
  { id = "audit", version = "0.1.0", catalog = "catalog" },
]
"""


class CatalogTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.root = Path(self.directory.name)
        self.fixture = Fixture(self.directory.name)

    def tearDown(self):
        self.directory.cleanup()

    def report(self, name, *argv, code=0):
        result = self.fixture.cli(*argv, check=False)
        self.assertEqual(result.returncode, code, result.stderr)
        output = json.loads(result.stdout)
        schema = json.loads(self.fixture.cli("schema", name).stdout)
        self.assertEqual(schema_errors(output, schema), [], name)
        self.assertNotEqual(schema_errors({}, schema), [], name)
        return output

    def write(self, base, files):
        for name, text in files.items():
            path = base / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text, encoding="utf-8")

    def git(self, base, *argv, payload=None):
        return subprocess.run(
            ["/usr/bin/git", "-C", base, *argv], input=payload, text=True,
            capture_output=True, check=True,
        ).stdout.strip()

    def commit(self, base, files):
        self.write(base, files)
        self.git(base, "add", "--", *files)
        tree = self.git(base, "write-tree")
        person = "Fixture <fixture@example.invalid> 0 +0000"
        body = f"tree {tree}\nauthor {person}\ncommitter {person}\n\nfixture\n"
        commit = self.git(base, "hash-object", "-t", "commit", "-w", "--stdin", payload=body)
        self.git(base, "update-ref", "refs/heads/main", commit)
        return commit

    def test_the_built_in_catalog_offers_a_preset_per_ecosystem(self):
        listed = self.report("catalog-list-output", "catalog", "list")
        self.assertEqual(listed["origin"], {"kind": "builtin"})
        names = {preset["name"] for preset in listed["presets"]}
        self.assertLessEqual({"rust-cli", "node-ts-lib", "python-uv"}, names)
        pins = {(preset["name"], preset["version"]) for preset in listed["presets"]}
        self.assertEqual(len(pins), len(listed["presets"]))
        self.assertTrue(all("problem" not in preset for preset in listed["presets"]))
        rust = next(
            p for p in listed["presets"]
            if p["name"] == "rust-cli" and p["version"] == "1.0.0"
        )
        shown = self.report(
            "catalog-show-output", "catalog", "show", "rust-cli", "--digest", rust["digest"],
        )
        self.assertEqual(shown["kind"], "preset")
        self.assertEqual(shown["digest"], rust["digest"])
        self.assertEqual(shown["manifest"]["name"], "rust-cli")
        wrong = self.fixture.cli("catalog", "show", "rust-cli", "--version", "9.9.9", check=False)
        self.assertNotEqual(wrong.returncode, 0)
        newer = self.report(
            "catalog-show-output", "catalog", "show", "rust-cli", "--version", "1.1.0",
        )
        self.assertNotEqual(newer["digest"], rust["digest"])
        verifiers = newer["manifest"]["verifications"]
        self.assertTrue(all(v["resources"]["work_mib"] >= 512 for v in verifiers))
        old = self.report(
            "catalog-show-output", "catalog", "show", "rust-cli", "--version", "1.0.0",
        )
        self.assertEqual(old["digest"], rust["digest"])
        self.assertTrue(all("resources" not in v for v in old["manifest"]["verifications"]))

    def test_a_directory_catalog_is_identified_by_its_files(self):
        base = self.root / "team"
        self.write(base, catalog_files())
        listed = self.report("catalog-list-output", "catalog", "list", "--dir", base)
        self.assertEqual(listed["origin"], {"kind": "directory", "path": str(base.resolve())})
        self.assertEqual([e["name"] for e in listed["extensions"]], ["review", "audit"])
        shown = self.report(
            "catalog-show-output", "catalog", "show", "audit", "--extension", "--dir", base,
        )
        self.assertEqual(shown["kind"], "extension")
        self.assertEqual(shown["path"], "audit")
        (base / "audit" / "guide.md").write_text("Changed.\n", encoding="utf-8")
        again = self.report("catalog-list-output", "catalog", "list", "--dir", base)
        self.assertNotEqual(again["digest"], listed["digest"])
        audit = next(e for e in again["extensions"] if e["name"] == "audit")
        self.assertNotEqual(audit["digest"], shown["digest"])

    def test_a_git_catalog_records_the_commit_it_was_read_at(self):
        source = self.root / "source"
        source.mkdir()
        self.git(source, "init", "-q")
        commit = self.commit(source, catalog_files())
        url = f"file://{source}"
        cache = self.root / "cache"
        source_args = ("--git", url, "--cache", cache)
        moving = self.report(
            "catalog-list-output", "catalog", "list", *source_args, "--ref", "main",
        )
        self.assertEqual(moving["origin"], {
            "kind": "git", "url": url, "reference": "main", "commit": commit, "pinned": False,
        })
        shutil.rmtree(source)
        pinned = self.report(
            "catalog-show-output", "catalog", "show", "review", "--extension",
            *source_args, "--ref", commit,
        )
        self.assertTrue(pinned["origin"]["pinned"])
        self.assertEqual(pinned["catalog_digest"], moving["digest"])
        gone = self.fixture.cli("catalog", "list", *source_args, "--ref", "main", check=False)
        self.assertNotEqual(gone.returncode, 0)
        for url in ("ext::sh -c id", "http://example.invalid/catalog.git"):
            refused = self.fixture.cli(
                "catalog", "list", "--git", url, "--ref", "main", "--cache", cache, check=False,
            )
            self.assertNotEqual(refused.returncode, 0, url)

    def test_pinned_extensions_report_what_they_apply(self):
        files = {".haydn.toml": POLICY, "Cargo.toml": "[package]\n", **catalog_files("catalog/")}
        tree = self.fixture.tree(files)
        at = ("--repo", ".", "--policy-ref", tree)
        listed = self.report("extension-list-output", "extension", "list", *at)
        self.assertEqual(listed["preset"]["name"], "rust-cli")
        self.assertEqual([e["pin"]["id"] for e in listed["extensions"]], ["review", "audit"])
        self.assertEqual(listed["extensions"][1]["applied"]["verifiers"], ["audit"])
        self.assertEqual(listed["diagnostics"], [])
        shown = self.report("extension-show-output", "extension", "show", "review", *at)
        self.assertEqual(shown["origin"], {"kind": "policy", "path": "catalog"})
        self.assertEqual(shown["skills"][0]["text"], "Read the diff twice.\n")
        checked = self.report("extension-check-output", "extension", "check", *at)
        self.assertTrue(checked["ok"])
        self.assertEqual(checked["pending"], [])

        files["catalog/audit/extension.toml"] = extension("audit", "review-lint")
        tree = self.fixture.tree(files)
        at = ("--repo", ".", "--policy-ref", tree)
        checked = self.report("extension-check-output", "extension", "check", *at, code=1)
        self.assertFalse(checked["ok"])
        self.assertEqual(checked["pending"], ["review-lint"])
        missing = self.fixture.cli("extension", "show", "absent", *at, check=False)
        self.assertNotEqual(missing.returncode, 0)


if __name__ == "__main__":
    unittest.main()
