"""scripts/package.py copies every skill as it is and names skills the way
each host resolves them (ADR 0067)."""

import importlib.util
import json
from pathlib import Path
import re
import tempfile
from unittest import mock
import unittest

ROOT = Path(__file__).resolve().parent.parent
SPEC = importlib.util.spec_from_file_location("package", ROOT / "scripts/package.py")
package = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(package)
VALIDATOR_SPEC = importlib.util.spec_from_file_location("validate_packages", ROOT / "scripts/validate-packages.py")
validator = importlib.util.module_from_spec(VALIDATOR_SPEC)
VALIDATOR_SPEC.loader.exec_module(validator)
SOURCE_SKILLS = sorted(p.name for p in (ROOT / "plugin/skills").iterdir() if (p / "SKILL.md").is_file())


class RenderTests(unittest.TestCase):
    def test_each_style_names_skills_as_its_host_resolves_them(self):
        text = "Load `haydn:build`, then `haydn:impact`; the `haydn` skill and `haydn-reviewer` stay."
        self.assertEqual(package.render_references(text, "plugin"), text)
        self.assertEqual(package.render_references(text, "prefix"),
                         "Load `haydn-build`, then `haydn-impact`; the `haydn` skill and `haydn-reviewer` stay.")
        self.assertEqual(package.render_references("`haydn:haydn` and `haydn:why`", "prefix"), "`haydn` and `haydn-why`")
        self.assertEqual(package.render_references(text, "uri"),
                         "Load `skill://build`, then `skill://impact`; the `haydn` skill and `haydn-reviewer` stay.")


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
        entry = (built / "skills/haydn-worker/SKILL.md").read_text()
        self.assertTrue(entry.startswith("---\nname: haydn-worker\n"))
        self.assertIn("\nuser-invocable: false\n", entry)

    def test_a_namespacing_host_keeps_the_source_text_and_inlines_nothing(self):
        built = self.build("claude")
        for name in SOURCE_SKILLS:
            source = (ROOT / "plugin/skills" / name / "SKILL.md").read_text()
            self.assertEqual((built / "skills" / name / "SKILL.md").read_text(), source, name)
        self.assertTrue((built / "skills/evaluate/references/reviewer.md").is_file())
        # The principles are one reference, carried by every skill that links it, not skills.
        self.assertFalse(list((built / "skills").glob("*principle*")))
        principles = (ROOT / "plugin/references/principles.md").read_text()
        for name in ("bugfix", "feature", "refactor", "design", "evaluate", "worker"):
            self.assertEqual((built / "skills" / name / "references/principles.md").read_text(), principles, name)
        self.assertTrue((built / "skills/worker/scripts/haydn").is_file())
        self.assertTrue((built / "skills/build/scripts/haydn").stat().st_mode & 0o111)

    def test_oh_my_pi_names_skills_by_uri(self):
        built = self.build("omp")
        router = (built / "skills/build/SKILL.md").read_text()
        self.assertIn("`skill://bugfix`", router)
        self.assertFalse(re.search(r"\bhaydn:[a-z]", router))


def skill_text(name, description, body):
    description = json.dumps(description, ensure_ascii=False)
    return f"---\nname: {name}\ndescription: {description}\n---\n\n{body}\n"


class SizeTests(unittest.TestCase):
    """ADR 0090: a skill's size is pressure, never a wall. Only the listing,
    which the host truncates, and the one-level references fail."""

    def tree(self, router_body="Route to `haydn:leaf`.", leaf_body="Do the thing.",
             description="Does a thing.", references=None):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        source = Path(directory.name)
        (source / "agents").mkdir()
        (source / "AGENTS.md").write_text("Agents.\n")
        for name, body in (("haydn", router_body), ("leaf", leaf_body)):
            (source / "skills" / name).mkdir(parents=True)
            (source / "skills" / name / "SKILL.md").write_text(skill_text(name, description, body))
        for name, text in (references or {}).items():
            path = source / "skills/leaf" / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text)
        patches = [mock.patch.object(validator, "SOURCE", source), mock.patch.object(validator, "baseline", lambda path: None)]
        for patch in patches:
            patch.start()
            self.addCleanup(patch.stop)
        return source

    SKILLS = {"haydn": {"type": "router"}, "leaf": {"type": "technique"}}

    def check(self, listing=8000, allowed=frozenset()):
        return validator.check_skills({"listing": listing}, self.SKILLS, allowed)

    def test_invalid_yaml_description_is_rejected(self):
        source = self.tree()
        target = source / "skills/haydn/SKILL.md"
        target.write_text(target.read_text().replace(
            '"Does a thing."', "An entry point: routes to a skill."))
        with self.assertRaisesRegex(ValueError, "description must be a JSON-quoted string"):
            self.check()

    def test_an_oversize_router_and_description_warn_but_pass(self):
        self.tree(router_body="Route to `haydn:leaf`. " + "word " * 5000, description="d" * 900)
        listing, rows = self.check()
        self.assertEqual(rows[0]["words"], 5003)
        self.assertEqual(rows[0]["desc"], 900)
        table = "\n".join(validator.size_table(rows))
        self.assertIn("5003", table)

    def test_a_listing_over_the_limit_fails(self):
        self.tree(description="d" * 100)
        self.assertEqual(self.check(listing=209)[0], 209)
        with self.assertRaisesRegex(ValueError, "skill listing has 209 characters"):
            self.check(listing=208)

    def test_a_leaf_links_a_reference_one_level_deep(self):
        self.tree(leaf_body="See [more](references/more.md#part).", references={"references/more.md": "Detail, no links."})
        self.check()

    def test_a_missing_or_misplaced_reference_fails(self):
        for target in ("references/missing.md", "references/deep/more.md", "references/more.txt"):
            with self.subTest(target=target):
                self.tree(leaf_body=f"See [more]({target}).", references={"references/more.md": "x", "references/deep/more.md": "x"})
                with self.assertRaisesRegex(ValueError, "must be references/NAME.md and exist"):
                    self.check()

    def test_a_reference_linking_another_reference_fails(self):
        for link in ("[b](other.md)", "[b](references/other.md#x)"):
            with self.subTest(link=link):
                self.tree(leaf_body="See [more](references/more.md).",
                          references={"references/more.md": f"Then {link}.", "references/other.md": "x"})
                with self.assertRaisesRegex(ValueError, "no further reference"):
                    self.check()

    def test_a_reference_may_link_itself_and_the_outside(self):
        self.tree(leaf_body="See [more](references/more.md).",
                  references={"references/more.md": "[up](#top), [here](more.md#a), [web](https://example.com/x.md)."})
        self.check()

    def test_a_known_nested_reference_passes_until_it_stops_nesting(self):
        self.tree(leaf_body="See [more](references/more.md).",
                  references={"references/more.md": "Then [b](other.md).", "references/other.md": "x"})
        self.check(allowed=frozenset({"more.md"}))
        self.tree(leaf_body="See [more](references/more.md).", references={"references/more.md": "No links."})
        with self.assertRaisesRegex(ValueError, "no longer link another reference"):
            self.check(allowed=frozenset({"more.md"}))

    def test_the_shipped_manifest_lists_only_the_listing_budget(self):
        budget = validator.skill_manifest()[0]
        self.assertEqual(set(budget), {"listing"})

    def table(self, before):
        rows = [{"name": "a", "type": "router", "words": 10, "desc": 50, "words_before": before, "desc_before": 40 if before is not None else None},
                {"name": "b", "type": "technique", "words": 5, "desc": 20, "words_before": 8, "desc_before": 20}]
        return "\n".join(validator.size_table(rows))

    def test_growth_against_main_is_flagged_and_totalled(self):
        table = self.table(before=4)
        self.assertRegex(table, r"a\s+router\s+10\s+50\s+\+6\s+\+10\s+grew \+6")
        self.assertRegex(table, r"(?m)b\s+technique\s+5\s+20\s+-3\s+\+0\s*$")
        self.assertEqual(table.count("grew"), 2)  # the skill and the total
        self.assertRegex(table, r"total\s+15\s+70\s+\+3\s+\+10\s+1 grew")

    def test_a_skill_that_shrank_or_held_is_not_flagged(self):
        self.assertNotIn("grew", self.table(before=10))

    def test_without_git_the_table_skips_the_delta(self):
        rows = [{"name": "a", "type": "router", "words": 10, "desc": 50, "words_before": None, "desc_before": None}]
        table = "\n".join(validator.size_table(rows))
        self.assertNotIn("grew", table)
        self.assertNotIn("Δ", table)
        self.assertIn("no delta", table)

    def test_a_skill_main_lacks_counts_as_grown_by_its_whole_body(self):
        self.tree(leaf_body="one two three")
        with mock.patch.object(validator, "baseline", lambda path: "" if "leaf" in path else skill_text("haydn", "Does a thing.", "Route to `haydn:leaf`.")):
            rows = self.check()[1]
        table = "\n".join(validator.size_table(rows))
        self.assertRegex(table, r"leaf\s+technique\s+3\s+\d+\s+\+3\s+\+\d+\s+grew \+3")

    def test_the_baseline_is_the_file_as_main_has_it(self):
        from subprocess import CompletedProcess

        resolved = CompletedProcess([], 0, "commit\n")
        shown = CompletedProcess([], 0, "[budget]\n")
        missing = CompletedProcess([], 128, "")
        with mock.patch.object(validator.subprocess, "run", side_effect=[resolved, shown, resolved, missing, missing]) as git:
            self.assertEqual(validator.baseline("plugin/skills.toml"), "[budget]\n")
            self.assertEqual(validator.baseline("plugin/no-such-file"), "")
            self.assertIsNone(validator.baseline("plugin/skills.toml"))
        self.assertEqual(git.call_args_list[1].args[0], ["git", "show", "origin/main:plugin/skills.toml"])


class WarningTests(unittest.TestCase):
    """Warnings never fail the build (ADR 0102); they name what to look at."""

    def test_a_skill_larger_than_what_the_host_keeps_at_compaction_warns(self):
        large = "x" * (validator.COMPACTION_TOKENS["claude"] * validator.CHARACTERS_PER_TOKEN + 8)
        self.assertIn("keeps the first 5000", validator.compaction_warning("claude", "big", large))
        self.assertIsNone(validator.compaction_warning("claude", "ok", "short"))
        self.assertIsNone(validator.compaction_warning("codex", "big", large), "no documented value")

    def test_no_packaged_skill_exceeds_the_claude_compaction_budget_today(self):
        for name in SOURCE_SKILLS:
            text = (ROOT / "plugin/skills" / name / "SKILL.md").read_text()
            self.assertIsNone(validator.compaction_warning("claude", name, text), name)

    def test_a_tool_another_host_has_is_flagged_where_the_host_lacks_it(self):
        text = "Ask with AskUserQuestion, then edit with apply_patch."
        self.assertEqual(validator.foreign_tools("codex", text), ["AskUserQuestion"])
        self.assertEqual(validator.foreign_tools("claude", text), ["apply_patch"])
        for host in validator.UNLINTED_HOSTS:
            self.assertEqual(validator.foreign_tools(host, text), [], host)
        self.assertEqual(validator.foreign_tools("claude", "Read the file with your own tools."), [])

    def test_every_host_is_linted_or_named_as_unlinted_and_none_is_both(self):
        self.assertEqual(set(validator.HOST_TOOLS) | set(validator.UNLINTED_HOSTS), set(validator.PACKAGES))
        self.assertFalse(set(validator.HOST_TOOLS) & set(validator.UNLINTED_HOSTS))

    def test_the_skill_set_names_no_foreign_tool_today(self):
        for host in validator.HOST_TOOLS:
            for name in SOURCE_SKILLS:
                text = (ROOT / "plugin/skills" / name / "SKILL.md").read_text()
                self.assertEqual(validator.foreign_tools(host, text), [], f"{host} {name}")

    def test_descriptions_that_share_most_of_their_words_collide(self):
        same = {"a": "Investigate how and why code behaves from pinned sources.",
                "b": "Investigate how code behaves and why, from pinned sources.",
                "c": "Render invoices as documents for accountants."}
        found = validator.description_overlaps(same)
        self.assertEqual([(left, right) for _, left, right in found], [("a", "b")])
        self.assertGreater(found[0][0], validator.OVERLAP_THRESHOLD)

    def test_the_current_descriptions_raise_no_overlap_warning(self):
        descriptions = {}
        for name in SOURCE_SKILLS:
            fields, _ = validator.frontmatter(ROOT / "plugin/skills" / name / "SKILL.md")
            descriptions[name] = fields["description"]
        routers = {"haydn", "plan", "build", "review"}
        self.assertEqual(validator.description_overlaps(descriptions, routers=routers), [])
        self.assertTrue(validator.description_overlaps(descriptions), "the routers read alike by design")


if __name__ == "__main__":
    unittest.main()
