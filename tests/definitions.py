import json
import os
import tempfile
import unittest

from conformance import Fixture, schema_errors


RUNNER = os.environ.get("HAYDN_TEST_LSP_RUNNER")


@unittest.skipUnless(RUNNER, "requires a local clangd runner image")
class DefinitionTests(unittest.TestCase):
    def confirm(self, fixture, *args, **options):
        report = fixture.confirm(*args, **options)
        schema = json.loads(fixture.cli("schema", "definitions-output").stdout)
        self.assertEqual(schema_errors(report, schema), [])
        return report

    def test_pinned_compilation_databases_change_resolution_with_identical_code(self):
        with tempfile.TemporaryDirectory() as folder:
            fixture = Fixture(folder)
            root = "/build provenance/project"
            path = "src/entry point.cc"
            header = "headers/routes.hpp"
            database = "metadata/compilation.json"
            source = '#include <routes.hpp>\nint entry() { return route(Argument(1)); }\n'
            source_header = (
                "#if SELECT_DECIMAL\nusing Argument = double;\n#else\nusing Argument = int;\n#endif\n"
                "int route(int value) { return value; }\n"
                "double route(double value) { return value; }\n"
            )
            directory = {"directory": root + "/out", "file": root + "/" + path}

            def entry(mode, *extra):
                return json.dumps([{**directory, "arguments": [
                    "/usr/bin/clang++-14", "-std=c++17", "-I", "../headers", "-D", f"SELECT_DECIMAL={mode}",
                    "-Wall", "-c", "../" + path, "-o", "objects/entry.o", *extra,
                ]}])

            remote_command = (
                "/usr/bin/clang++-14 -std=c++17 -I../headers -DSELECT_DECIMAL=1 -Wall "
                "-c '../src/entry point.cc' -o 'objects/renamed output.o'"
            )
            baseline = fixture.tree({path: source, header: source_header, database: entry(0)})
            configured = fixture.tree({database: json.dumps([{**directory, "command": remote_command}])})
            outside = fixture.tree({database: entry(1, "-I", "/outside/inputs")})
            unknown = fixture.tree({database: entry(1, "-fopenmp")})
            ambiguous = fixture.tree({database: json.dumps(json.loads(entry(0)) + json.loads(entry(1)))})
            equivalent = fixture.tree({database: json.dumps([{
                **directory, "command": remote_command.replace("SELECT_DECIMAL=1", "SELECT_DECIMAL=0"),
            }])})
            self.assertNotEqual(equivalent, baseline)
            fixture.tree({database: entry(0)})
            baseline_ref = "refs/haydn/compile-baseline"
            fixture.git("update-ref", baseline_ref, baseline)
            offset = str(source.index("route(Argument"))
            args = (
                "definitions", "--base", baseline_ref, "--path", path, "--context", header,
                "--base-byte", offset, "--candidate-byte", offset, "--language", "cpp",
                "--compile-db", database, "--compile-root", root, *json.loads(RUNNER),
            )
            result = self.confirm(fixture, 
                (*args, "--candidate", configured), "analyze",
                before_confirm=lambda: fixture.git("update-ref", baseline_ref, outside),
            )
            self.assertEqual(result["comparison"], "changed_locations", result)
            self.assertIs(result["configuration_changed"], True)
            for side, tree, macro, declaration in (
                ("baseline", baseline, 0, "int route"), ("candidate", configured, 1, "double route"),
            ):
                observation = result[side]
                self.assertEqual(observation["occurrence"]["tree"], tree)
                self.assertEqual(observation["status"], "resolved", observation)
                provider = observation["provider"]
                self.assertEqual(provider["configuration_source"], database)
                config = provider["configuration"]
                self.assertEqual(config["compile_directory"], "/repo/sources/out")
                self.assertIn("/repo/sources/headers", config["compile_flags"])
                self.assertIn(f"-DSELECT_DECIMAL={macro}", config["compile_flags"])
                start = source_header.index(declaration) + declaration.index("route")
                self.assertEqual(observation["locations"], [{"path": header, "start_byte": start, "end_byte": start + 5}])

            fixture.git("update-ref", baseline_ref, baseline)
            same = self.confirm(fixture, (*args, "--candidate", equivalent), "analyze")
            self.assertEqual(same["comparison"], "same_locations", same)
            self.assertIs(same["configuration_changed"], False)
            for tree, diagnostic in ((outside, "outside the declared repository root"),
                                     (unknown, "unsupported compile argument"),
                                     (ambiguous, "multiple entries for the selected file")):
                excluded = self.confirm(fixture, (*args, "--candidate", tree), "analyze")
                self.assertEqual(excluded["comparison"], "coverage_incomplete", excluded)
                self.assertEqual(excluded["baseline"]["status"], "resolved")
                self.assertEqual(excluded["candidate"]["status"], "unavailable")
                self.assertIn(diagnostic, excluded["candidate"]["diagnostic"])

    def test_resolves_both_pinned_definitions_in_a_selected_header(self):
        with tempfile.TemporaryDirectory() as folder:
            fixture = Fixture(folder)
            path = "module/entry point.cc"
            header = "module/route% rules.hpp"
            first_line = '#include "route% rules.hpp"\n'
            call_prefix = "int entry() { /* 🧪 */ return "
            sources = {header: "int route(int value) { return value; }\ndouble route(double value) { return value; }\n"}
            baseline_source = first_line + call_prefix + "route(1); }\n"
            candidate_source = first_line + call_prefix + "route(1.0); }\n"
            baseline = fixture.tree({**sources, path: baseline_source})
            candidate = fixture.tree({path: candidate_source})
            fixture.tree({path: "int unrelated;\n", header: "int erased;\n"})
            baseline_ref = "refs/haydn/review-baseline"
            fixture.git("update-ref", baseline_ref, baseline)
            offset = len((first_line + call_prefix).encode())
            args = (
                "definitions", "--base", baseline_ref, "--candidate", candidate, "--path", path,
                "--base-byte", str(offset), "--candidate-byte", str(offset), "--language", "cpp",
                *json.loads(RUNNER),
            )
            blocked = fixture.cli(*args, "--context", header, check=False)
            self.assertNotEqual(blocked.returncode, 0)
            self.assertIn("requires an interactive terminal", blocked.stderr)
            result = self.confirm(fixture, 
                (*args, "--context", header), "analyze",
                before_confirm=lambda: fixture.git("update-ref", baseline_ref, candidate),
            )
            self.assertEqual(result["comparison"], "changed_locations", result)
            for side, tree, declaration in (
                ("baseline", baseline, "int route"), ("candidate", candidate, "double route"),
            ):
                observation = result[side]
                self.assertEqual(observation["status"], "resolved", observation)
                self.assertEqual(observation["occurrence"], {"tree": tree, "path": path, "byte": offset})
                self.assertIn("clangd", observation["provider"]["server"])
                self.assertTrue(observation["provider"]["version"])
                self.assertEqual(observation["coverage_gaps"], [])
                start = sources[header].index(declaration) + declaration.index("route")
                self.assertEqual(observation["locations"], [{"path": header, "start_byte": start, "end_byte": start + 5}])
                encoding = observation["encoding"]
                units = {"utf-8": len(call_prefix.encode()), "utf-16": len(call_prefix.encode("utf-16-le")) // 2,
                         "utf-32": len(call_prefix)}
                self.assertEqual(observation["provider_position"], {"line": 1, "character": units[encoding]})

            missing = self.confirm(fixture, args, "analyze")
            self.assertEqual(missing["comparison"], "coverage_incomplete")
            for side in ("baseline", "candidate"):
                self.assertEqual(missing[side]["status"], "partial", missing)
                self.assertIn("source_diagnostics_errors", missing[side]["coverage_gaps"])
                self.assertEqual(missing[side]["locations"], [])

    def test_c_uses_the_configured_dialect_and_rejects_invalid_source_positions(self):
        with tempfile.TemporaryDirectory() as folder:
            fixture = Fixture(folder)
            path = "component/entry"
            text = "int shared(void);\nint entry(void) { return shared(); }\n"
            offset = text.rindex("shared")
            tree = fixture.tree({path: text})
            args = (
                "definitions", "--base", tree, "--candidate", tree, "--path", path,
                "--base-byte", str(offset), "--language", "c", *json.loads(RUNNER),
            )
            result = self.confirm(fixture, (*args, "--candidate-byte", str(offset)), "analyze")
            self.assertEqual(result["comparison"], "same_locations", result)
            self.assertEqual(result["baseline"]["provider"]["configuration"]["language"], "c")
            rejected = self.confirm(fixture, (*args, "--candidate-byte", str(len(text) + 1)), "analyze")
            self.assertEqual(rejected["comparison"], "coverage_incomplete", rejected)
            self.assertEqual(rejected["baseline"]["status"], "resolved")
            self.assertEqual(rejected["candidate"]["status"], "unavailable")
            self.assertIn("valid source position", rejected["candidate"]["diagnostic"])


if __name__ == "__main__":
    unittest.main(verbosity=2)
