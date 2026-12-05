"""A host package declares the hooks it ships (ADR 0105).

Codex 0.174 runs plugin hooks that the manifest declares, and a package that
ships `hooks/hooks.json` without declaring it leaves a session without any
Haydn hook while looking normal. `validate-packages.py` fails that package
before release; these tests show it failing on the shape the 0.7.0 Codex
package had and passing on the shipped one.
"""

import importlib.util
import json
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
spec = importlib.util.spec_from_file_location("validate_packages", ROOT / "scripts/validate-packages.py")
validate = importlib.util.module_from_spec(spec)
spec.loader.exec_module(validate)


class PackageHookTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.dist = tempfile.TemporaryDirectory()
        for host in ("claude", "codex", "omp", "opencode", "cursor", "agents"):
            subprocess.run([sys.executable, str(ROOT / "scripts/package.py"), host, "--no-binaries",
                            "--output", cls.dist.name], check=True, capture_output=True)

    @classmethod
    def tearDownClass(cls):
        cls.dist.cleanup()

    def package(self, host):
        return Path(self.dist.name) / validate.PACKAGES[host]

    def test_every_shipped_package_declares_the_hooks_it_ships(self):
        for host in validate.PACKAGES:
            validate.check_capabilities(host, self.package(host))

    def test_the_codex_manifest_names_the_hooks_file_it_ships(self):
        manifest = json.loads((self.package("codex") / ".codex-plugin/plugin.json").read_text())
        self.assertEqual(manifest["hooks"], "./hooks/hooks.json")
        self.assertTrue((self.package("codex") / "hooks/hooks.json").is_file())

    def test_a_codex_package_that_ships_hooks_without_declaring_them_fails(self):
        copy = Path(self.dist.name) / "undeclared"
        shutil.copytree(self.package("codex"), copy)
        manifest = copy / ".codex-plugin/plugin.json"
        data = json.loads(manifest.read_text())
        del data["hooks"]
        manifest.write_text(json.dumps(data))
        with self.assertRaisesRegex(ValueError, "does not declare its hooks"):
            validate.check_capabilities("codex", copy)

    def test_a_manifest_that_names_another_file_fails(self):
        copy = Path(self.dist.name) / "elsewhere"
        shutil.copytree(self.package("codex"), copy)
        manifest = copy / ".codex-plugin/plugin.json"
        data = json.loads(manifest.read_text())
        data["hooks"] = "./hooks/other.json"
        manifest.write_text(json.dumps(data))
        with self.assertRaisesRegex(ValueError, "not the shipped"):
            validate.check_capabilities("codex", copy)

    def test_a_package_without_its_hooks_file_fails(self):
        copy = Path(self.dist.name) / "missing"
        shutil.copytree(self.package("claude"), copy)
        (copy / "hooks/hooks.json").unlink()
        with self.assertRaisesRegex(ValueError, "lacks hooks/hooks.json"):
            validate.check_capabilities("claude", copy)

    def test_the_table_agrees_with_the_events_the_wiring_reports(self):
        copy = Path(self.dist.name) / "drift"
        shutil.copytree(self.package("claude"), copy)
        wiring = json.loads((copy / "hooks/hooks.json").read_text())
        del wiring["hooks"]["SubagentStop"]
        (copy / "hooks/hooks.json").write_text(json.dumps(wiring))
        with self.assertRaisesRegex(ValueError, "capability table says"):
            validate.check_capabilities("claude", copy)

    def test_every_host_that_wires_hooks_is_in_the_table(self):
        table = json.loads((ROOT / "plugin/hosts/capabilities.json").read_text())
        for host in validate.HOOK_FILES:
            names = table["package"][host]
            for name in [names] if isinstance(names, str) else names:
                self.assertTrue(table["hosts"][name]["hooks"], name)
                self.assertTrue(table["hosts"][name]["events"], name)


if __name__ == "__main__":
    unittest.main()
