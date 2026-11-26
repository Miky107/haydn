import json
from pathlib import Path
import shlex
import shutil
import subprocess
import tempfile
import unittest

from conformance import BINARY, Fixture, schema_errors


class StructuralTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.fixture = Fixture(self.root)

    def compare(self, baseline, candidate, binary=BINARY):
        result = subprocess.run(
            [binary, "structural", "--repo", ".", "--base", baseline, "--candidate", candidate],
            cwd=self.fixture.repo, capture_output=True, text=True, check=True, timeout=25,
        )
        report = json.loads(result.stdout)
        schema = json.loads(self.fixture.cli("schema", "structural-output").stdout)
        self.assertEqual(schema_errors(report, schema), [])
        return report

    def test_moved_call_in_all_bundled_dialects(self):
        cases = {
            "export.go": (
                "go", "tree-sitter-go", "exportRows",
                "package exports\nfunc exportRows(ready bool) { BODY }\n",
                "if ready { flush() }", "flush()",
            ),
            "Exporter.java": (
                "java", "tree-sitter-java", "exportRows",
                "class Exporter { void exportRows(boolean ready) { BODY } }\n",
                "if (ready) { flush(); }", "flush();",
            ),
            "export.rs": (
                "rust", "tree-sitter-rust", "export_rows",
                "fn export_rows(ready: bool) { BODY }\n",
                "if ready { flush(); }", "flush();",
            ),
            "export.py": (
                "python", "tree-sitter-python", "export_rows",
                "def export_rows(ready):\n    BODY\n",
                "if ready:\n        flush()", "flush()",
            ),
            "export.js": (
                "javascript", "tree-sitter-javascript", "exportRows",
                "function exportRows(ready) { BODY }\n",
                "if (ready) { flush(); }", "flush();",
            ),
            "export.ts": (
                "typescript", "tree-sitter-typescript", "exportRows",
                "function exportRows(ready: boolean) { BODY }\n",
                "if (ready) { flush(); }", "flush();",
            ),
            "export.tsx": (
                "tsx", "tree-sitter-typescript", "ExportRows",
                "function ExportRows(ready: boolean) { BODY return <div/>; }\n",
                "if (ready) { flush(); }", "flush();",
            ),
            "export.jl": (
                "julia", "tree-sitter-julia", "export_rows",
                "function export_rows(ready)\n    BODY\nend\n",
                "if ready\n        flush()\n    end", "flush()",
            ),
            "Exporter.cs": (
                "csharp", "tree-sitter-c-sharp", "ExportRows",
                "class Exporter { void ExportRows(bool ready) { BODY } }\n",
                "if (ready) { flush(); }", "flush();",
            ),
            "export.kt": (
                "kotlin", "tree-sitter-kotlin-ng", "exportRows",
                "fun exportRows(ready: Boolean) {\n    BODY\n}\n",
                "if (ready) { flush() }", "flush()",
            ),
            "export.swift": (
                "swift", "tree-sitter-swift", "exportRows",
                "func exportRows(ready: Bool) {\n    BODY\n}\n",
                "if ready { flush() }", "flush()",
            ),
            "export.php": (
                "php", "tree-sitter-php", "exportRows",
                "<?php\nfunction exportRows($ready) {\n    BODY\n}\n",
                "if ($ready) { flush(); }", "flush();",
            ),
            "export.rb": (
                "ruby", "tree-sitter-ruby", "export_rows",
                "def export_rows(ready)\n  BODY\nend\n",
                "if ready\n    flush()\n  end", "flush()",
            ),
        }
        before = {path: template.replace("BODY", guarded) for path, (_, _, _, template, guarded, _) in cases.items()}
        after = {path: template.replace("BODY", direct) for path, (_, _, _, template, _, direct) in cases.items()}
        baseline = self.fixture.tree(before)
        candidate = self.fixture.tree(after)
        self.fixture.tree({"export.py": "different_from_requested_tree(\n"})
        output = self.compare(baseline, candidate)
        self.assertEqual(output, self.compare(baseline, candidate))
        self.assertEqual((output["baseline"], output["candidate"]), (baseline, candidate))
        self.assertIsNone(output["diagnostic"])
        self.assertEqual(len(output["git_changes"]), len(cases))
        structural = output["structural"]
        self.assertEqual((structural["baseline"], structural["candidate"]), (baseline, candidate))
        self.assertEqual(structural["provider"]["method"], "tree-sitter-named-functions-v1")
        reports = {entry["path"]: entry for entry in structural["files"]}
        self.assertEqual(set(reports), set(cases))
        for path, (dialect, grammar, name, *_) in cases.items():
            with self.subTest(path=path):
                report = reports[path]
                self.assertEqual((report["before"], report["after"]), ("parsed", "parsed"))
                self.assertEqual(report["dialect"], dialect)
                self.assertEqual(report["grammar"]["package"], grammar)
                facts = {fact["kind"]: fact for fact in report["facts"]}
                self.assertEqual(set(facts), {"function_syntax_changed", "call_context_changed"})
                function = facts["function_syntax_changed"]
                symbol = ["Exporter", name] if path.startswith("Exporter") else [name]
                self.assertEqual(function["before"]["symbol"], symbol)
                self.assertEqual(function["after"]["symbol"], symbol)
                self.assertEqual((function["before"]["direct_calls"], function["after"]["direct_calls"]), (1, 1))
                self.assertEqual((function["before"]["control_constructs"], function["after"]["control_constructs"]), (1, 0))
                call = facts["call_context_changed"]
                self.assertEqual(len(call["before"]["context"]), 1)
                self.assertIn(call["before"]["context"][0]["kind"], {"if_statement", "if_expression", "if"})
                self.assertIn("ready", call["before"]["context"][0]["condition"])
                self.assertEqual(call["after"]["context"], [])
                for contents, side in ((before, "before"), (after, "after")):
                    span = call[side]["span"]
                    self.assertEqual(contents[path].encode()[span["start_byte"]:span["end_byte"]], b"flush()")
                    self.assertEqual(call[side]["expression"], "flush()")

    def test_method_scope_excludes_other_owners_and_nested_functions(self):
        source = (
            "class Writer { run() { const inner = () => flush(); BODY } }\n"
            "class Reader { run() { flush(); } }\n"
        )
        baseline = self.fixture.tree({"io.ts": source.replace("BODY", "if (ready) flush();")})
        candidate = self.fixture.tree({"io.ts": source.replace("BODY", "flush();")})
        report = self.compare(baseline, candidate)["structural"]["files"][0]
        self.assertEqual((report["before"], report["after"]), ("parsed", "parsed"))
        changed, moved = report["facts"]
        self.assertEqual(changed["kind"], "function_syntax_changed")
        self.assertEqual(changed["after"]["symbol"], ["Writer", "run"])
        self.assertEqual((changed["before"]["direct_calls"], changed["after"]["direct_calls"]), (1, 1))
        self.assertEqual(moved["kind"], "call_context_changed")
        self.assertEqual(moved["symbol"], ["Writer", "run"])

    def test_preserves_gaps_and_does_not_guess_duplicate_calls(self):
        padding = "// " + "padding " * 8000 + "\n"
        baseline = self.fixture.tree({
            "bad.py": "def example():\n    pass\n",
            "duplicate.rs": "fn f(ready: bool) { if ready { flush(); } flush(); }\n",
            "layout.rs": "fn f() { flush(); }\n",
            "large.rs": "fn f() {}\n",
            "options.toml": "depth = 1\n",
            "pipe.rs": padding + "fn f() { flush(); }\n",
            "removed.rs": "fn old() {}\n",
        })
        self.fixture.git("rm", "--cached", "-q", "removed.rs")
        candidate = self.fixture.tree({
            "added.rs": "fn new() {}\n",
            "bad.py": "def example(\n",
            "duplicate.rs": "fn f(ready: bool) { flush(); }\n",
            "layout.rs": "fn f() {\n    // café\n    flush();\n}\n",
            "large.rs": "// " + "x" * (64 * 1024) + "\n",
            "options.toml": "depth = 2\n",
            "pipe.rs": padding + "fn f() { reset(); }\n",
        })
        output = self.compare(baseline, candidate)
        self.assertIsNone(output["diagnostic"])
        observed = {entry["path"]: entry for entry in output["structural"]["files"]}
        for path, statuses in {
            "added.rs": ("absent", "parsed"),
            "bad.py": ("parsed", "syntax_error"),
            "duplicate.rs": ("parsed", "parsed"),
            "layout.rs": ("parsed", "parsed"),
            "large.rs": ("parsed", "source_unavailable"),
            "options.toml": ("grammar_unavailable", "grammar_unavailable"),
            "pipe.rs": ("parsed", "parsed"),
            "removed.rs": ("parsed", "absent"),
        }.items():
            self.assertEqual((observed[path]["before"], observed[path]["after"]), statuses)
        for path in ("bad.py", "layout.rs", "large.rs", "options.toml"):
            self.assertEqual(observed[path]["facts"], [])
        self.assertEqual([fact["kind"] for fact in observed["added.rs"]["facts"]], ["function_added"])
        self.assertEqual([fact["kind"] for fact in observed["removed.rs"]["facts"]], ["function_removed"])
        self.assertEqual(
            [fact["kind"] for fact in observed["duplicate.rs"]["facts"]],
            ["function_syntax_changed", "call_correspondence_unresolved"],
        )
        self.assertEqual(
            [fact["kind"] for fact in observed["pipe.rs"]["facts"]],
            ["function_syntax_changed", "call_removed", "call_added"],
        )

    def test_analysis_budget_is_a_file_coverage_gap(self):
        baseline = self.fixture.tree({"deep.js": "function outer() { flush(); }\n"})
        candidate = self.fixture.tree({
            "deep.js": "function outer() { " + "wrap(" * 490 + "flush()" + ")" * 490 + "; }\n",
            "other.rs": "fn other() {}\n",
        })
        output = self.compare(baseline, candidate)
        self.assertIsNone(output["diagnostic"])
        deep, other = output["structural"]["files"]
        self.assertEqual((deep["before"], deep["after"], deep["facts"]), ("parsed", "analysis_limit", []))
        self.assertEqual((other["before"], other["after"]), ("absent", "parsed"))

    def test_missing_or_inconsistent_provider_leaves_git_inventory(self):
        baseline = self.fixture.tree({"f.rs": "fn f() { if ok { flush(); } }\n"})
        candidate = self.fixture.tree({"f.rs": "fn f() { flush(); }\n"})
        complete = self.compare(baseline, candidate)
        coordinator = self.root / "haydn"
        shutil.copy2(BINARY, coordinator)
        missing = self.compare(baseline, candidate, coordinator)
        self.assertIsNone(missing["structural"])
        self.assertIn("unavailable", missing["diagnostic"])
        self.assertEqual(missing["git_changes"], complete["git_changes"])
        structural = complete["structural"]
        structural["files"][0]["facts"][0]["before"]["span"]["start_line"] = 300
        reply = self.root / "reply.json"
        reply.write_text(json.dumps(structural), encoding="utf-8")
        provider = self.root / "haydn-structural"
        provider.write_text(
            "#!/bin/sh\n/bin/cat >/dev/null\n/bin/cat " + shlex.quote(str(reply)) + "\n",
            encoding="utf-8",
        )
        provider.chmod(0o700)
        inconsistent = self.compare(baseline, candidate, coordinator)
        self.assertIsNone(inconsistent["structural"])
        self.assertIn("outside its source", inconsistent["diagnostic"])
        self.assertEqual(inconsistent["git_changes"], complete["git_changes"])


if __name__ == "__main__":
    unittest.main(verbosity=2)
