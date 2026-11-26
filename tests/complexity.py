import json
from pathlib import Path
import shlex
import shutil
import subprocess
import sys
import tempfile
import unittest

from conformance import BINARY, Fixture, schema_errors


class ComplexityTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.fixture = Fixture(self.root)

    def compare(self, baseline, candidate, binary=BINARY):
        result = subprocess.run(
            [binary, "complexity", "--repo", ".", "--base", baseline, "--candidate", candidate],
            cwd=self.fixture.repo, capture_output=True, text=True, check=True, timeout=30,
        )
        report = json.loads(result.stdout)
        schema = json.loads(self.fixture.cli("schema", "complexity-output").stdout)
        self.assertEqual(schema_errors(report, schema), [])
        return report

    def test_bundled_methods_match_named_functions_across_registered_dialects(self):
        sources = {
            "branches.rs": (
                "fn branches(a: bool, b: bool, c: bool) { if a && b { if c { x(); } } }\n",
                "fn branches(a: bool, b: bool, c: bool) { if a { x(); } }\n",
                "rust", "tree-sitter-rust 0.20.3",
            ),
            "branches.py": (
                "def branches(a, b, c):\n    if a and b:\n        if c:\n            x()\n",
                "def branches(a, b, c):\n    if a:\n        x()\n",
                "python", "tree-sitter-python 0.20.2",
            ),
            "branches.js": (
                "function branches(a, b, c) { if (a && b) { if (c) x(); } }\n",
                "function branches(a, b, c) { if (a) x(); }\n",
                "javascript", "tree-sitter-javascript 0.20.0",
            ),
            "branches.ts": (
                "function branches(a: boolean, b: boolean, c: boolean) { if (a && b) { if (c) x(); } }\n",
                "function branches(a: boolean, b: boolean, c: boolean) { if (a) x(); }\n",
                "typescript", "tree-sitter-typescript 0.20.1",
            ),
            "branches.tsx": (
                "function branches(a: boolean, b: boolean, c: boolean) { if (a && b) { if (c) return <b/>; } }\n",
                "function branches(a: boolean, b: boolean, c: boolean) { if (a) return <b/>; }\n",
                "tsx", "tree-sitter-typescript 0.20.1",
            ),
        }
        before = {path: item[0] for path, item in sources.items()}
        after = {path: item[1] for path, item in sources.items()}
        baseline = self.fixture.tree(before)
        candidate = self.fixture.tree(after)
        self.fixture.tree({"branches.rs": "fn branches("})
        output = self.compare(baseline, candidate)
        self.assertEqual(output, self.compare(baseline, candidate))
        self.assertIsNone(output["complexity_diagnostic"])
        report = output["complexity"]
        self.assertEqual((report["baseline"], report["candidate"]), (baseline, candidate))
        self.assertEqual(report["provider"], "rust-code-analysis")
        self.assertEqual(report["provider_version"], "0.0.25")
        self.assertEqual(report["method"], "rca-function-local-v1")
        self.assertEqual(report["parser"], "tree-sitter 0.20.9")
        self.assertEqual({file["path"] for file in report["files"]}, set(sources))
        for file in report["files"]:
            path = file["path"]
            with self.subTest(path=path):
                self.assertEqual((file["dialect"], file["grammar"]), sources[path][2:])
                unit, = file["units"]
                self.assertEqual(unit["symbol"], ["branches"])
                self.assertEqual(unit["before"]["scores"], {"cyclomatic": 4, "cognitive": 4})
                self.assertEqual(unit["after"]["scores"], {"cyclomatic": 2, "cognitive": 1})
                self.assertEqual(unit["delta"], {"cyclomatic": -2, "cognitive": -3})
                for side, text in (("before", before[path]), ("after", after[path])):
                    span = unit[side]["span"]
                    self.assertEqual(text.encode()[span["start_byte"]:span["end_byte"]], text.rstrip().encode())

    def test_structural_method_measures_the_remaining_dialects(self):
        sources = {
            "Branches.java": (
                "class B { void branches(boolean a, boolean b, boolean c) { if (a && b) { if (c) x(); } } }\n",
                "class B { void branches(boolean a, boolean b, boolean c) { if (a) x(); } }\n",
                "java", "tree-sitter-java 0.23.5",
            ),
            "Branches.cs": (
                "class B { void branches(bool a, bool b, bool c) { if (a && b) { if (c) x(); } } }\n",
                "class B { void branches(bool a, bool b, bool c) { if (a) x(); } }\n",
                "csharp", "tree-sitter-c-sharp 0.24.0",
            ),
            "branches.kt": (
                "fun branches(a: Boolean, b: Boolean, c: Boolean) { if (a && b) { if (c) x() } }\n",
                "fun branches(a: Boolean, b: Boolean, c: Boolean) { if (a) x() }\n",
                "kotlin", "tree-sitter-kotlin-ng 1.1.0",
            ),
            "branches.swift": (
                "func branches(a: Bool, b: Bool, c: Bool) { if a && b { if c { x() } } }\n",
                "func branches(a: Bool, b: Bool, c: Bool) { if a { x() } }\n",
                "swift", "tree-sitter-swift 0.7.4",
            ),
            "branches.php": (
                "<?php\nfunction branches($a, $b, $c) { if ($a && $b) { if ($c) x(); } }\n",
                "<?php\nfunction branches($a, $b, $c) { if ($a) x(); }\n",
                "php", "tree-sitter-php 0.25.2",
            ),
            "branches.rb": (
                "def branches(a, b, c)\n  if a && b\n    x if c\n  end\nend\n",
                "def branches(a, b, c)\n  x if a\nend\n",
                "ruby", "tree-sitter-ruby 0.23.1",
            ),
            "branches.jl": (
                "function branches(a, b, c)\n  if a && b\n    if c\n      x()\n    end\n  end\nend\n",
                "function branches(a, b, c)\n  if a\n    x()\n  end\nend\n",
                "julia", "tree-sitter-julia 0.23.1",
            ),
        }
        before = {path: item[0] for path, item in sources.items()}
        after = {path: item[1] for path, item in sources.items()}
        output = self.compare(self.fixture.tree(before), self.fixture.tree(after))
        self.assertIsNone(output["complexity_diagnostic"])
        report = output["complexity"]
        self.assertEqual(report["provider"], "haydn-structural")
        self.assertEqual(report["method"], "tree-sitter-function-local-v1")
        self.assertEqual(report["parser"], "tree-sitter 0.27.2")
        self.assertEqual({file["path"] for file in report["files"]}, set(sources))
        for file in report["files"]:
            path = file["path"]
            with self.subTest(path=path):
                self.assertEqual((file["dialect"], file["grammar"]), sources[path][2:])
                unit, = file["units"]
                self.assertEqual(unit["symbol"][-1], "branches")
                self.assertEqual(unit["before"]["scores"], {"cyclomatic": 4, "cognitive": 4})
                self.assertEqual(unit["after"]["scores"], {"cyclomatic": 2, "cognitive": 1})
                self.assertEqual(unit["delta"], {"cyclomatic": -2, "cognitive": -3})
                increments = [(item["increment"], item["nesting"]) for item in unit["before"]["contributions"]]
                self.assertEqual(sorted(increments), [(1, 0), (1, 1), (2, 1)])

    def test_structural_method_scores_else_chains_switches_and_handlers(self):
        sources = {
            "Route.java": (
                "class R { int route(int k, boolean a) {\n"
                "  if (a) { return 1; } else if (k > 2) { return 2; } else { return 3; }\n"
                "  switch (k) { case 1: return 1; case 2: return 2; default: return 0; }\n"
                "  try { x(); } catch (Exception e) { for (;;) { y(); } }\n"
                "  return a ? 1 : 0;\n} }\n"
            ),
            "route.kt": (
                "fun route(k: Int, a: Boolean): Int {\n"
                "  if (a) { return 1 } else if (k > 2) { return 2 } else { return 3 }\n"
                "  when (k) { 1 -> x()\n 2 -> y()\n else -> z() }\n"
                "  try { x() } catch (e: Exception) { for (i in 0..k) { y() } }\n"
                "  return if (a || k > 0 || k < -1) 1 else 0\n}\n"
            ),
            "route.rb": (
                "def route(k, a)\n"
                "  if a then 1 elsif k > 2 then 2 else 3 end\n"
                "  case k\n  when 1 then x\n  when 2 then y\n  else z\n  end\n"
                "  begin\n    x\n  rescue StandardError\n    while k > 0 do k -= 1 end\n  end\n"
                "  a ? 1 : 0\nend\n"
            ),
        }
        baseline = self.fixture.tree({path: "\n" for path in sources})
        file_reports = self.compare(baseline, self.fixture.tree(sources))["complexity"]["files"]
        expected = {
            "Route.java": ({"cyclomatic": 8, "cognitive": 8},
                           [("if_statement", 1), ("if_statement", 1), ("block", 1), ("switch_expression", 1),
                            ("catch_clause", 1), ("for_statement", 2), ("ternary_expression", 1)]),
            "route.kt": ({"cyclomatic": 10, "cognitive": 10},
                         [("if_expression", 1), ("if_expression", 1), ("else", 1), ("when_expression", 1),
                          ("catch_block", 1), ("for_statement", 2), ("if_expression", 1), ("binary_expression", 1), ("else", 1)]),
            "route.rb": ({"cyclomatic": 8, "cognitive": 8},
                         [("if", 1), ("elsif", 1), ("else", 1), ("case", 1),
                          ("rescue", 1), ("while", 2), ("conditional", 1)]),
        }
        for file in file_reports:
            with self.subTest(path=file["path"]):
                unit, = file["units"]
                scores, contributions = expected[file["path"]]
                self.assertEqual(unit["after"]["scores"], scores)
                self.assertEqual([(item["construct"], item["increment"]) for item in unit["after"]["contributions"]],
                                 contributions)

    def test_extraction_nested_functions_and_recursion(self):
        baseline = self.fixture.tree({
            "exports.rs": (
                "fn export(ready: bool, dry: bool) { if ready { flush(); } if dry { log(); } }\n"
                "fn outer() { fn inner() { if yes { flush(); } } }\n"
                "fn recursive(n: i32) -> i32 { n }\n"
            ),
        })
        candidate = self.fixture.tree({
            "exports.rs": (
                "fn export(ready: bool, dry: bool) { handle(ready, dry); }\n"
                "fn handle(ready: bool, dry: bool) { if ready { flush(); } if dry { log(); } }\n"
                "fn outer() { fn inner() { if yes && other { flush(); } } }\n"
                "fn recursive(n: i32) -> i32 { recursive(n) }\n"
            ),
        })
        file, = self.compare(baseline, candidate)["complexity"]["files"]
        by_symbol = {tuple(unit["symbol"]): unit for unit in file["units"]}
        self.assertEqual(by_symbol[("export",)]["delta"], {"cyclomatic": -2, "cognitive": -2})
        added = by_symbol[("handle",)]
        self.assertEqual(added["change"], "added")
        self.assertIsNone(added["before"])
        self.assertIsNone(added["delta"])
        self.assertEqual(added["after"]["scores"], {"cyclomatic": 3, "cognitive": 2})
        self.assertEqual(by_symbol[("outer",)]["before"]["scores"], {"cyclomatic": 1, "cognitive": 0})
        self.assertEqual(by_symbol[("outer",)]["delta"], {"cyclomatic": 0, "cognitive": 0})
        self.assertEqual(by_symbol[("outer", "inner")]["delta"], {"cyclomatic": 1, "cognitive": 1})
        self.assertEqual(by_symbol[("recursive",)]["after"]["scores"], {"cyclomatic": 1, "cognitive": 0})

    def test_equally_low_scores_preserve_or_break_the_same_contract(self):
        baseline_source = (
            "def route(empty, background):\n"
            "    if empty:\n        return 'header'\n"
            "    if background:\n        return 'enqueue'\n"
            "    return 'write'\n"
        )
        table = (
            "routes = {(False, False): 'write', (False, True): 'enqueue', (True, False): 'header', EXTRA}\n"
            "def route(empty, background):\n"
            "    return routes.get((empty, background), 'enqueue')\n"
        )
        complete_source = table.replace("EXTRA", "(True, True): 'header'")
        incomplete_source = table.replace("EXTRA", "")
        baseline = self.fixture.tree({"route.py": baseline_source})
        complete = self.fixture.tree({"route.py": complete_source})
        incomplete = self.fixture.tree({"route.py": incomplete_source})
        for subject in (complete, incomplete):
            file, = self.compare(baseline, subject)["complexity"]["files"]
            route, = file["units"]
            self.assertEqual(route["symbol"], ["route"])
            self.assertEqual(route["before"]["scores"], {"cyclomatic": 3, "cognitive": 2})
            self.assertEqual(route["after"]["scores"], {"cyclomatic": 1, "cognitive": 0})

        def observed_routes(source):
            workload = (
                "import json\n"
                "print(json.dumps([route(a, b) for a in (False, True) for b in (False, True)]))\n"
            )
            run = subprocess.run(
                [sys.executable, "-I", "-c", source + workload],
                capture_output=True, text=True, check=True, timeout=5,
            )
            return json.loads(run.stdout)

        accepted = ["write", "enqueue", "header", "header"]
        self.assertEqual(observed_routes(baseline_source), accepted)
        self.assertEqual(observed_routes(complete_source), accepted)
        self.assertEqual(observed_routes(incomplete_source), ["write", "enqueue", "header", "enqueue"])

    def test_coverage_gaps_preserve_structural_facts_and_skip_delta(self):
        baseline = self.fixture.tree({
            "classes.ts": "class A { run() { start(); } } class B { run() { start(); } }\n",
            "callbacks.js": "const callback = () => start();\n",
            "broken.py": "def f():\n    x()\n",
            "export.go": "package exporter\nfunc export() { if ready { flush() } }\n",
            "types.py": "def identity(value):\n    return value\n",
        })
        candidate = self.fixture.tree({
            "classes.ts": "class A { run() { start(); } }\nclass B { run() { if (ok) start(); } }\n",
            "callbacks.js": "const callback = () => { if (ok) start(); };\n",
            "broken.py": "def f(\n",
            "export.go": "package exporter\nfunc export() { flush() }\n",
            "types.py": "def identity[T](value: T) -> T:\n    return value\n",
        })
        output = self.compare(baseline, candidate)
        files = {file["path"]: file for file in output["complexity"]["files"]}
        methods, = files["classes.ts"]["units"]
        self.assertEqual(methods["symbol"], ["B", "run"])
        self.assertEqual(methods["before"]["status"], "ambiguous_metric_unit")
        self.assertEqual(methods["after"]["scores"], {"cyclomatic": 2, "cognitive": 1})
        self.assertIsNone(methods["delta"])
        callback, = files["callbacks.js"]["units"]
        self.assertEqual(callback["before"]["status"], "unmatched_metric_unit")
        self.assertIsNone(callback["delta"])
        self.assertEqual(files["broken.py"]["status"], "structural_coverage_gap")
        self.assertIsNone(output["complexity"]["method"])
        self.assertEqual(
            {provider["method"] for provider in output["complexity"]["providers"]},
            {"rca-function-local-v1", "go-function-recursion-in-file-v1"},
        )
        go_unit, = files["export.go"]["units"]
        self.assertEqual(go_unit["delta"], {"cyclomatic": -1, "cognitive": -1})
        modern, = files["types.py"]["units"]
        self.assertEqual(modern["before"]["scores"], {"cyclomatic": 1, "cognitive": 0})
        self.assertEqual(modern["after"]["status"], "metric_syntax_error")
        self.assertIsNone(modern["delta"])
        go = next(file for file in output["structural"]["files"] if file["path"] == "export.go")
        self.assertIn("call_context_changed", [fact["kind"] for fact in go["facts"]])

    def test_go_anchors_contributions_and_recursion_to_physical_source(self):
        template = (
            "package fixtures\n"
            "// café\n"
            "type A struct{}; type B struct{}\n"
            "//line adjusted.go:220\n"
            "func (a A) Run() { flush() }; func (b B) Run() { BODY }\n"
            "func first(n int) int { FIRST }\n"
            "func second(n int) int { SECOND }\n"
            "func self(n int) int { SELF }\n"
            "func closure(a bool) { LOCAL }\n"
        )
        before = (template.replace("BODY", "if a && b { if c { flush() } }")
                  .replace("FIRST", "return n").replace("SECOND", "return n")
                  .replace("SELF", "return n").replace("LOCAL", "flush()"))
        after = (template.replace("BODY", "if a { flush() }")
                 .replace("FIRST", "return second(n)").replace("SECOND", "return first(n)")
                 .replace("SELF", "return self(n)")
                 .replace("LOCAL", "fn := func() { if a { flush() } }; fn()"))
        baseline = self.fixture.tree({"fixtures.go": before})
        candidate = self.fixture.tree({"fixtures.go": after})
        result = self.compare(baseline, candidate)["complexity"]
        self.assertEqual(result["method"], "go-function-recursion-in-file-v1")
        self.assertEqual(result["parser"], "go/parser go1.27.4")
        self.assertEqual(result["provider_version"], "gocyclo 0.6.0; gocognit 1.3.0")
        file, = result["files"]
        functions = {tuple(unit["symbol"]): unit for unit in file["units"]}
        run = functions[("receiver B", "Run")]
        self.assertNotIn(("receiver A", "Run"), functions)
        self.assertEqual(run["before"]["scores"], {"cyclomatic": 4, "cognitive": 4})
        self.assertEqual(run["after"]["scores"], {"cyclomatic": 2, "cognitive": 1})
        self.assertEqual(run["before"]["span"]["start_line"], 5)
        self.assertEqual(run["after"]["span"]["start_line"], 5)
        cognitive = run["before"]["contributions"]
        self.assertEqual([(c["construct"], c["increment"], c["nesting"]) for c in cognitive],
                         [("if", 1, 0), ("&&", 1, 0), ("if", 2, 1)])
        for item in cognitive:
            construct = item["construct"].encode()
            self.assertEqual(before.encode()[item["byte"]:item["byte"] + len(construct)], construct)
            self.assertEqual(item["line"], 5)
        for name in ("first", "second", "self"):
            with self.subTest(name=name):
                function = functions[(name,)]
                self.assertEqual(function["delta"], {"cyclomatic": 0, "cognitive": 1})
                reason, = function["after"]["contributions"]
                self.assertEqual(reason["construct"], "recursion")
        self.assertEqual(functions[("closure",)]["after"]["scores"], {"cyclomatic": 2, "cognitive": 2})

    def test_go_provider_failure_preserves_other_metric_and_syntax_evidence(self):
        before_go = "package p\nfunc run() { if ready { flush() } }\n"
        after_go = "package p\nfunc run() { flush() }\n"
        baseline = self.fixture.tree({"scan.go": before_go, "scan.rs": "fn run() { if ok { flush(); } }\n"})
        candidate = self.fixture.tree({"scan.go": after_go, "scan.rs": "fn run() { flush(); }\n"})
        complete = self.compare(baseline, candidate)
        coordinator = self.root / "haydn"
        for executable in ("haydn", "haydn-complexity", "haydn-structural"):
            shutil.copy2(BINARY.with_name(executable), self.root / executable)

        missing = self.compare(baseline, candidate, coordinator)
        self.assertEqual(missing["structural"], complete["structural"])
        go, rust = missing["complexity"]["files"]
        self.assertEqual(go["status"], "metric_provider_failed")
        self.assertIn("unavailable", go["diagnostic"])
        self.assertEqual(rust["units"][0]["delta"], {"cyclomatic": -1, "cognitive": -1})

        raw = subprocess.run(
            [BINARY.with_name("haydn-go-complexity")],
            input=json.dumps({
                "schema_version": 1, "baseline": baseline, "candidate": candidate,
                "files": [{"path": "scan.go", "dialect": "go", "before": before_go, "after": after_go}],
            }),
            capture_output=True, text=True, check=True, timeout=15,
        )
        response = json.loads(raw.stdout)
        response["files"][0]["before"]["units"][0]["contributions"][0]["line"] = 220
        reply = self.root / "reply.json"
        reply.write_text(json.dumps(response), encoding="utf-8")
        provider = self.root / "haydn-go-complexity"
        provider.write_text(
            "#!/bin/sh\n/bin/cat >/dev/null\n/bin/cat " + shlex.quote(str(reply)) + "\n",
            encoding="utf-8",
        )
        provider.chmod(0o700)
        inconsistent = self.compare(baseline, candidate, coordinator)
        failed_go, unaffected_rust = inconsistent["complexity"]["files"]
        self.assertEqual(failed_go["status"], "metric_provider_failed")
        self.assertIn("inconsistent file observation", failed_go["diagnostic"])
        self.assertEqual(unaffected_rust, rust)
        self.assertEqual(inconsistent["structural"], complete["structural"])

    def test_missing_or_mismatched_metric_provider_leaves_syntax(self):
        before = "fn scan() { if ready { flush(); } }\n"
        after = "fn scan() { flush(); }\n"
        baseline = self.fixture.tree({"scan.rs": before})
        candidate = self.fixture.tree({"scan.rs": after})
        complete = self.compare(baseline, candidate)
        self.assertIsNone(complete["complexity_diagnostic"])
        coordinator = self.root / "haydn"
        shutil.copy2(BINARY, coordinator)
        shutil.copy2(BINARY.with_name("haydn-structural"), self.root / "haydn-structural")
        missing = self.compare(baseline, candidate, coordinator)
        self.assertIsNone(missing["complexity"])
        self.assertIn("unavailable", missing["complexity_diagnostic"])
        self.assertEqual(missing["structural"], complete["structural"])
        response = json.loads(subprocess.run(
            [BINARY.with_name("haydn-complexity")],
            input=json.dumps({
                "schema_version": 1, "baseline": baseline, "candidate": candidate,
                "files": [{"path": "scan.rs", "dialect": "rust", "before": before, "after": after}],
            }),
            capture_output=True, text=True, check=True, timeout=15,
        ).stdout)
        response["provider_version"] = "0.0.24"
        reply = self.root / "reply.json"
        reply.write_text(json.dumps(response), encoding="utf-8")
        provider = self.root / "haydn-complexity"
        provider.write_text(
            "#!/bin/sh\n/bin/cat >/dev/null\n/bin/cat " + shlex.quote(str(reply)) + "\n",
            encoding="utf-8",
        )
        provider.chmod(0o700)
        inconsistent = self.compare(baseline, candidate, coordinator)
        self.assertIsNone(inconsistent["complexity"])
        self.assertIn("provider identity", inconsistent["complexity_diagnostic"])
        self.assertEqual(inconsistent["structural"], complete["structural"])


if __name__ == "__main__":
    unittest.main(verbosity=2)
