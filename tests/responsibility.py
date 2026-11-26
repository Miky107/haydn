import json
from pathlib import Path
import subprocess
import tempfile
import unittest

from conformance import BINARY, Fixture, schema_errors


OWNER = """def header_name(value):
    cleaned = value.strip().lower()
    parts = [part for part in cleaned.split(" ") if part]
    if not parts:
        return "column"
    return "_".join(parts)
"""

COPY = OWNER.replace("header_name", "tidy_header").replace("column", "field")

INLINE = """def export_rows(rows, title):
    name = ""
    for char in title:
        if char.isalnum():
            name += char.lower()
        elif name and not name.endswith("_"):
            name += "_"
    return [name] + rows
"""


class ResponsibilityTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.fixture = Fixture(Path(directory.name))

    def run_command(self, command, baseline, candidate, *argv):
        result = subprocess.run(
            [BINARY, command, "--repo", ".", "--base", baseline, "--candidate", candidate, *argv],
            cwd=self.fixture.repo, capture_output=True, text=True, check=True, timeout=60,
        )
        report = json.loads(result.stdout)
        schema = json.loads(self.fixture.cli("schema", f"{command}-output").stdout)
        self.assertEqual(schema_errors(report, schema), [])
        self.assertEqual((report["baseline"], report["candidate"]), (baseline, candidate))
        self.assertIsNone(report["diagnostic"])
        return report

    def similar(self, baseline, candidate, *argv):
        report = self.run_command("similar", baseline, candidate, *argv)
        self.assertEqual(report, self.run_command("similar", baseline, candidate, *argv))
        return report

    def test_surface_reports_exported_declarations_in_each_dialect(self):
        before = {
            "lib.rs": "pub fn load(path: &str) -> u8 { 1 }\nfn helper() {}\npub fn keep() {}\n",
            "api.go": "package api\nfunc Load(p string) int { return 1 }\nfunc Old() {}\n",
            "api.py": "def load(path):\n    return 1\n",
            "api.ts": "export function load(p: string): number { return 1 }\n",
            "Api.java": "public class Api { public int load(String p) { return 1; } }\n",
            "broken.py": "def ok():\n    pass\n",
        }
        after = {
            "lib.rs": "pub fn load(path: &str, limit: usize) -> u8 { 1 }\npub fn helper() {}\nfn keep() {}\n",
            "api.go": "package api\nfunc Load(p string) int { return 2 }\nfunc New() {}\n",
            "api.py": "def load(path):\n    return 2\ndef _private():\n    pass\nclass Store:\n    def save(self, row):\n        pass\n",
            "api.ts": "export function load(p: string, q: number): number { return 1 }\nfunction local() {}\n",
            "Api.java": "public class Api { int load(String p) { return 1; } }\n",
            "broken.py": "def ok(:\n",
            "notes.txt": "plain\n",
        }
        baseline = self.fixture.tree(before)
        candidate = self.fixture.tree(after)
        report = self.run_command("surface", baseline, candidate)
        self.assertEqual(report, self.run_command("surface", baseline, candidate))
        self.assertEqual(report["provider"]["method"], "tree-sitter-declared-units-v1")
        changes = {(change["path"], ".".join(change["symbol"]), change["change"]) for change in report["changes"]}
        self.assertEqual(changes, {
            ("lib.rs", "load", "signature_changed"),
            ("lib.rs", "helper", "exported"),
            ("lib.rs", "keep", "unexported"),
            ("api.go", "Old", "removed"),
            ("api.go", "New", "added"),
            ("api.py", "Store", "added"),
            ("api.py", "Store.save", "added"),
            ("api.ts", "load", "signature_changed"),
            ("Api.java", "Api.load", "unexported"),
        })
        signature = next(change for change in report["changes"] if change["symbol"] == ["load"] and change["path"] == "lib.rs")
        self.assertEqual(signature["before"]["signature"], "pub fn load(path: &str) -> u8")
        self.assertEqual(signature["after"]["signature"], "pub fn load(path: &str, limit: usize) -> u8")
        coverage = {entry["path"]: (entry["before"], entry["after"]) for entry in report["files"]}
        self.assertEqual(coverage["broken.py"], ("parsed", "syntax_error"))
        self.assertEqual(coverage["notes.txt"], ("absent", "grammar_unavailable"))
        self.assertFalse(any(change["path"] in {"broken.py", "notes.txt"} for change in report["changes"]))

    def test_surface_follows_export_lists_and_assigned_functions(self):
        baseline = self.fixture.tree({"notes.txt": "plain\n"})
        candidate = self.fixture.tree({
            "mod.py": "__all__ = ['load', 'Store']\ndef load():\n    pass\ndef save():\n    pass\nclass Store:\n    def put(self):\n        pass\n    def _hide(self):\n        pass\n",
            "lib.js": "function a() {}\nconst b = () => 1;\nfunction c() {}\nexport { a, b as bee };\nexports.d = function () {};\nexport class K {\n  run = () => 1;\n  #hide = () => 2;\n}\n",
        })
        report = self.run_command("surface", baseline, candidate)
        changes = {(change["path"], ".".join(change["symbol"]), change["change"]) for change in report["changes"]}
        self.assertEqual(changes, {
            ("mod.py", "load", "added"),
            ("mod.py", "Store", "added"),
            ("mod.py", "Store.put", "added"),
            ("lib.js", "a", "added"),
            ("lib.js", "b", "added"),
            ("lib.js", "exports.d", "added"),
            ("lib.js", "K", "added"),
            ("lib.js", "K.run", "added"),
        })

    def test_surface_reports_julia_exports(self):
        baseline = self.fixture.tree({"Api.jl": "module Api\nexport load\nload(p) = 1\nhelper() = 2\nend\n"})
        candidate = self.fixture.tree({"Api.jl": (
            "module Api\nexport load, Store, square\n"
            "function load(p::String, n::Int)::Int where T\n    1\nend\n"
            "helper() = 2\nBase.show(io::IO, s) = print(io)\n"
            "square = x -> x * x\nstruct Store{T} <: Any\n    v::T\nend\nabstract type Shape end\nend\n"
        )})
        report = self.run_command("surface", baseline, candidate)
        changes = {(change["path"], ".".join(change["symbol"]), change["change"]) for change in report["changes"]}
        self.assertEqual(changes, {
            ("Api.jl", "Api.load", "signature_changed"),
            ("Api.jl", "Api.Store", "added"),
            ("Api.jl", "Api.square", "added"),
        })
        [coverage] = report["files"]
        self.assertEqual((coverage["dialect"], coverage["after"]), ("julia", "parsed"))

    def test_surface_follows_declared_visibility(self):
        baseline = self.fixture.tree({
            "Api.cs": "namespace N {\npublic class Api {\n  public int Load(string p) { return 1; }\n  public void Keep() {}\n}\n}\n",
            "Api.kt": "class Api {\n  fun load(p: String): Int = 1\n}\n",
            "Api.swift": "public class Api {\n  public func load(p: String) -> Int { return 1 }\n}\n",
        })
        candidate = self.fixture.tree({
            "Api.cs": (
                "namespace N {\npublic class Api {\n  public int Load(string p, int n) { return 1; }\n"
                "  void Keep() {}\n  public Api() {}\n  int Hidden() { return 1; }\n}\n"
                "public interface IShape {\n  int Area();\n}\n"
                "internal class Inner {\n  public void Run() {}\n}\n}\n"
            ),
            "Api.kt": (
                "class Api {\n  fun load(p: String, n: Int): Int = 1\n  private fun hidden() = 1\n"
                "  val sq = { v: Int -> v * v }\n}\n"
                "internal interface Shape {\n  fun area(): Int\n}\nobject Reg {\n  fun get() {}\n}\n"
            ),
            "Api.swift": (
                "public class Api {\n  public func load(p: String, n: Int) -> Int { return 1 }\n"
                "  func hidden() {}\n  public init() {}\n}\n"
                "public protocol Shape {\n  func area() -> Int\n}\n"
                "extension Api {\n  public func more() {}\n}\nstruct S {}\n"
            ),
        })
        report = self.run_command("surface", baseline, candidate)
        changes = {(change["path"], ".".join(change["symbol"]), change["change"]) for change in report["changes"]}
        self.assertEqual(changes, {
            ("Api.cs", "Api.Load", "signature_changed"),
            ("Api.cs", "Api.Keep", "unexported"),
            ("Api.cs", "Api.Api", "added"),
            ("Api.cs", "IShape", "added"),
            ("Api.cs", "IShape.Area", "added"),
            ("Api.kt", "Api.load", "signature_changed"),
            ("Api.kt", "Api.sq", "added"),
            ("Api.kt", "Reg", "added"),
            ("Api.kt", "Reg.get", "added"),
            ("Api.swift", "Api.load", "signature_changed"),
            ("Api.swift", "Api.init", "added"),
            ("Api.swift", "Shape", "added"),
            ("Api.swift", "Shape.area", "added"),
            ("Api.swift", "Api.more", "added"),
        })
        dialects = {entry["path"]: entry["dialect"] for entry in report["files"]}
        self.assertEqual(dialects, {"Api.cs": "csharp", "Api.kt": "kotlin", "Api.swift": "swift"})

    def test_surface_follows_php_and_ruby_visibility(self):
        baseline = self.fixture.tree({
            "api.php": "<?php\nclass Api {\n  public function load($p) { return 1; }\n  function keep() {}\n}\n",
            "api.rb": "class Api\n  def load(p)\n    1\n  end\n  def keep; end\nend\n",
        })
        candidate = self.fixture.tree({
            "api.php": (
                "<?php\nnamespace N;\nclass Api {\n  public function load($p, $n) { $f = fn($v) => $v; return 1; }\n"
                "  private function keep() {}\n  protected function guarded() {}\n}\n"
                "interface Shape { public function area(); }\ntrait Loud { function shout() {} }\n"
                "function helper() {}\n$sq = fn($v) => $v * $v;\n"
            ),
            "api.rb": (
                "module Store\n  class Api\n    def load(p, n)\n      1\n    end\n    def self.build; end\n"
                "    private\n    def keep; end\n    public\n    def again; end\n  end\n"
                "  private def gone; end\nend\nclass Api\n  def load(p, n)\n    1\n  end\n"
                "  protected def keep; end\nend\ndef helper; end\n"
            ),
        })
        report = self.run_command("surface", baseline, candidate)
        changes = {(change["path"], ".".join(change["symbol"]), change["change"]) for change in report["changes"]}
        self.assertEqual(changes, {
            ("api.php", "Api.load", "signature_changed"),
            ("api.php", "Api.keep", "unexported"),
            ("api.php", "Shape", "added"),
            ("api.php", "Shape.area", "added"),
            ("api.php", "Loud", "added"),
            ("api.php", "Loud.shout", "added"),
            ("api.php", "helper", "added"),
            ("api.rb", "Api.load", "signature_changed"),
            ("api.rb", "Api.keep", "unexported"),
            ("api.rb", "Store", "added"),
            ("api.rb", "Store.Api", "added"),
            ("api.rb", "Store.Api.load", "added"),
            ("api.rb", "Store.Api.build", "added"),
            ("api.rb", "Store.Api.again", "added"),
            ("api.rb", "helper", "added"),
        })
        dialects = {entry["path"]: entry["dialect"] for entry in report["files"]}
        self.assertEqual(dialects, {"api.php": "php", "api.rb": "ruby"})

    def test_standalone_utility_is_matched_to_the_existing_owner(self):
        baseline = self.fixture.tree({"export/csv.py": OWNER, "export/writer.py": "def write(rows):\n    return rows\n"})
        candidate = self.fixture.tree({"util/text.py": COPY})
        report = self.similar(baseline, candidate)
        method = report["method"]
        self.assertEqual((method["shingle"], method["threshold"], method["min_size"]), (4, 0.8, 40))
        self.assertIn("jaccard", method["score"])
        [subject] = report["subjects"]
        self.assertEqual((subject["path"], subject["symbol"], subject["change"]), ("util/text.py", ["tidy_header"], "added"))
        [match] = subject["matches"]
        self.assertEqual((match["path"], match["symbol"]), ("export/csv.py", ["header_name"]))
        self.assertEqual((match["score"], match["shared"], match["union"]), (1.0, match["union"], match["union"]))
        self.assertEqual((match["placement"], match["baseline"]), ("elsewhere", "unchanged"))
        self.assertEqual(report["scope"]["tree"], candidate)

    def test_inline_reimplementation_with_a_different_structure_is_not_matched(self):
        baseline = self.fixture.tree({"export/csv.py": OWNER, "export/rows.py": "def export_rows(rows, title):\n    return [header_name(title)] + rows\n"})
        candidate = self.fixture.tree({"export/rows.py": INLINE})
        report = self.similar(baseline, candidate)
        [subject] = report["subjects"]
        self.assertEqual((subject["symbol"], subject["change"]), (["export_rows"], "changed"))
        self.assertEqual(subject["matches"], [])
        scope = report["scope"]
        self.assertEqual((scope["eligible_files"], scope["parsed_files"], scope["omitted_files"]), (2, 2, 0))
        self.assertEqual(scope["incomplete"], [])
        loose = self.similar(baseline, candidate, "--threshold", "0")
        [subject] = loose["subjects"]
        [match] = subject["matches"]
        self.assertEqual(match["symbol"], ["header_name"])
        self.assertLess(match["score"], 0.8)

    def test_identical_normalization_under_separate_requirements_keeps_the_match(self):
        ui = OWNER.replace("header_name", "label_text").replace("column", "label")
        baseline = self.fixture.tree({"export/csv.py": OWNER, "ui/labels.py": "def label_text(value):\n    return value\n"})
        candidate = self.fixture.tree({"ui/labels.py": ui})
        report = self.similar(baseline, candidate)
        [subject] = report["subjects"]
        [match] = subject["matches"]
        self.assertEqual((match["path"], match["score"]), ("export/csv.py", 1.0))
        self.assertEqual(set(match), {"path", "symbol", "span", "size", "shared", "union", "score", "placement", "baseline"})

    def test_capped_index_leaves_coverage_partial(self):
        baseline = self.fixture.tree({"export/csv.py": OWNER, "a/other.py": "def other():\n    pass\n"})
        candidate = self.fixture.tree({"util/text.py": COPY})
        report = self.similar(baseline, candidate, "--max-files", "1")
        scope = report["scope"]
        self.assertEqual((scope["max_files"], scope["eligible_files"], scope["omitted_files"]), (1, 3, 1))
        [subject] = report["subjects"]
        self.assertEqual(subject["matches"], [])
        self.assertEqual(self.similar(baseline, candidate)["subjects"][0]["matches"][0]["path"], "export/csv.py")

    def test_registry_locates_the_owner_beyond_a_capped_index(self):
        registry = (
            'schema_version = 1\n[[owners]]\ncontract = "csv-header"\npath = "export/csv.py"\n'
            'symbol = ["header_name"]\ngoverns = ["util", "export"]\n'
        )
        baseline = self.fixture.tree({".haydn.toml": registry, "export/csv.py": OWNER, "a/other.py": "def other():\n    pass\n"})
        candidate = self.fixture.tree({"util/text.py": COPY})
        report = self.similar(baseline, candidate, "--max-files", "1")
        self.assertEqual(report["scope"]["omitted_files"], 1)
        [subject] = report["subjects"]
        self.assertEqual((subject["matches"], subject["owners"]), ([], ["csv-header"]))
        self.assertEqual((report["registry"]["status"], report["registry"]["policy_tree"]), ("declared", baseline))
        [owner] = report["registry"]["owners"]
        self.assertEqual((owner["path"], owner["resolution"], owner["span"]["start_line"]), ("export/csv.py", "resolved", 1))

        stale = self.fixture.tree({"export/csv.py": OWNER.replace("header_name", "column_name"), "util/text.py": COPY})
        report = self.similar(baseline, stale, "--max-files", "1")
        self.assertEqual(report["registry"]["owners"][0]["resolution"], "stale_symbol")
        surface = self.run_command("surface", baseline, stale)
        self.assertEqual(surface["registry"]["owners"][0]["resolution"], "stale_symbol")
        removed = [change for change in surface["changes"] if change["symbol"] == ["header_name"]]
        self.assertEqual([(change["change"], change["owners"]) for change in removed], [("removed", ["csv-header"])])

        broken = self.fixture.tree({".haydn.toml": registry.replace("governs", "governed"), "util/text.py": COPY})
        report = self.similar(broken, candidate, "--max-files", "1")
        self.assertEqual(report["registry"]["status"], "unavailable")
        self.assertIn("unknown field", report["registry"]["diagnostic"])
        self.assertNotIn("owners", report["subjects"][0])
        plain = self.similar(self.fixture.tree({".haydn.toml": "schema_version = 1\n"}), candidate)
        self.assertEqual((plain["registry"]["status"], plain["registry"]["owners"]), ("not_declared", []))

    def test_existing_bypass_and_incomplete_baseline(self):
        baseline = self.fixture.tree({"export/csv.py": OWNER, "util/text.py": COPY + "\ndef other():\n    pass\n"})
        candidate = self.fixture.tree({"util/text.py": COPY + "\ndef other():\n    return 1\n"})
        report = self.similar(baseline, candidate, "--min-size", "5")
        symbols = [subject["symbol"] for subject in report["subjects"]]
        self.assertEqual(symbols, [["other"]])
        broken = self.fixture.tree({"util/text.py": COPY + "\ndef other(:\n"})
        candidate = self.fixture.tree({"util/text.py": COPY + "\ndef other():\n    return 2\n"})
        report = self.similar(broken, candidate)
        [subject] = report["subjects"]
        self.assertEqual((subject["symbol"], subject["change"]), (["tidy_header"], "unknown"))
        self.assertEqual(subject["matches"][0]["path"], "export/csv.py")
        self.assertEqual(report["scope"]["small_subjects"][0]["symbol"], ["other"])

    def test_matches_name_the_baseline_state_of_the_existing_unit(self):
        baseline = self.fixture.tree({"export/csv.py": OWNER.replace("column", "col")})
        candidate = self.fixture.tree({"export/csv.py": OWNER, "export/copy.py": COPY})
        report = self.similar(baseline, candidate)
        found = {subject["path"]: subject for subject in report["subjects"]}
        self.assertEqual(found["export/csv.py"]["change"], "changed")
        self.assertEqual(found["export/copy.py"]["matches"][0]["baseline"], "changed")
        self.assertEqual(found["export/copy.py"]["matches"][0]["placement"], "same_directory")

    def test_invalid_settings_are_rejected(self):
        tree = self.fixture.tree({"a.py": OWNER})
        result = self.fixture.cli("similar", "--base", tree, "--candidate", tree, "--threshold", "1.5", check=False)
        self.assertNotEqual(result.returncode, 0)


if __name__ == "__main__":
    unittest.main()
