"""scripts/package.py copies every skill as it is and names skills the way
each host resolves them (ADR 0067)."""

import importlib.util
from pathlib import Path
import re
import tempfile
import unittest

ROOT = Path(__file__).resolve().parent.parent
SPEC = importlib.util.spec_from_file_location("package", ROOT / "scripts/package.py")
package = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(package)
SOURCE_SKILLS = sorted(p.name for p in (ROOT / "plugin/skills").iterdir() if (p / "SKILL.md").is_file())


class RenderTests(unittest.TestCase):
    def test_each_style_names_skills_as_its_host_resolves_them(self):
        text = "Load `haydn:build`, then `haydn:principle-one-owner`; the `haydn` skill and `haydn-reviewer` stay."
        self.assertEqual(package.render_references(text, "plugin"), text)
        self.assertEqual(package.render_references(text, "prefix"),
                         "Load `haydn-build`, then `haydn-principle-one-owner`; the `haydn` skill and `haydn-reviewer` stay.")
        self.assertEqual(package.render_references("`haydn:haydn` and `haydn:why`", "prefix"), "`haydn` and `haydn-why`")
        self.assertEqual(package.render_references(text, "uri"),
                         "Load `skill://build`, then `skill://principle-one-owner`; the `haydn` skill and `haydn-reviewer` stay.")


class PackageTests(unittest.TestCase):
    def build(self, host):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        package.package(host, Path(directory.name), None, [], bundle=False)
        return Path(directory.name) / package.HOSTS[host]["output"]

    def test_a_flat_host_gets_every_skill_renamed_and_every_reference_rewritten(self):
        built = self.build("opencode")
        names = sorted(p.name for p in (built / "skills").iterdir())
        self.assertEqual(names, sorted(package.skill_name(n, True) for n in SOURCE_SKILLS))
        for document in built.rglob("*.md"):
            self.assertNotRegex(document.read_text(), r"\bhaydn:[a-z]", document)
        self.assertIn("`haydn-worker`", (built / "agents/haydn-evaluator.md").read_text())
        entry = (built / "skills/haydn-principle-one-owner/SKILL.md").read_text()
        self.assertTrue(entry.startswith("---\nname: haydn-principle-one-owner\n"))
        self.assertIn("\nuser-invocable: false\n", entry)

    def test_a_namespacing_host_keeps_the_source_text_and_inlines_nothing(self):
        built = self.build("claude")
        for name in SOURCE_SKILLS:
            source = (ROOT / "plugin/skills" / name / "SKILL.md").read_text()
            self.assertEqual((built / "skills" / name / "SKILL.md").read_text(), source, name)
        self.assertTrue((built / "skills/evaluate/references/reviewer.md").is_file())
        self.assertFalse((built / "skills/principle-one-owner/scripts").exists())
        self.assertTrue((built / "skills/worker/scripts/haydn").is_file())
        self.assertTrue((built / "skills/build/scripts/haydn").stat().st_mode & 0o111)

    def test_oh_my_pi_names_skills_by_uri(self):
        built = self.build("omp")
        router = (built / "skills/build/SKILL.md").read_text()
        self.assertIn("`skill://bugfix`", router)
        self.assertFalse(re.search(r"\bhaydn:[a-z]", router))


if __name__ == "__main__":
    unittest.main()
