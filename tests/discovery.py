import json
import os
from pathlib import Path
import shlex
import tempfile
import unittest

from conformance import Fixture, opening, request, schema_errors


def discover(fixture, baseline, *options):
    return json.loads(fixture.cli("discover", "--policy-ref", baseline, *options).stdout)


class DiscoveryTests(unittest.TestCase):
    def test_searches_selected_guides_without_assuming_a_repository_layout(self):
        with tempfile.TemporaryDirectory() as folder:
            fixture = Fixture(folder)
            guide = "handbook/release gates.md"
            linked_guide = "handbook/linked.md"
            untracked_guide = "handbook/working copy.md"
            command = "/bin/sh operations/check-mirror.sh"
            fixture.tree({
                guide: f"# Mirror reconciliation\nRun `{command}` to check agreement.\n",
                "modules/reference/state.txt": "value\n",
                "operations/check-mirror.sh": "touch discovery-executed\n",
            })
            (fixture.repo / linked_guide).symlink_to(Path(guide).name)
            fixture.git("add", "--", linked_guide)
            baseline = fixture.pinned(fixture.git("write-tree"))
            fixture.tree({guide: "# Mirror reconciliation\nRun `/bin/sh changed-guide.sh`.\n"})
            (fixture.repo / untracked_guide).write_text(f"Run `{command}`.\n")
            options = ("--scope", "modules/reference", "--intent", "reconciliation")

            self.assertEqual(discover(fixture, baseline, *options)["command_discovery"]["candidates"], [])
            result = discover(fixture, baseline, *options, "--instruction-source", guide,
                              "--instruction-source", guide, "--instruction-source", linked_guide,
                              "--instruction-source", untracked_guide)
            self.assertEqual(result["policy_tree"], baseline)
            self.assertEqual(result["policy_sources"], [])
            self.assertEqual(result["verifications"], [])
            report = result["command_discovery"]
            item, = report["candidates"]
            self.assertEqual((item["path"], item["line"], item["command"]), (guide, 2, command))
            self.assertNotIn("argv", item)
            self.assertEqual(report["examined_sources"], 1)
            self.assertEqual(report["coverage_gaps"], [
                {"path": path, "reason": "instruction_source_unavailable"}
                for path in (linked_guide, untracked_guide)
            ])
            self.assertFalse((fixture.repo / "discovery-executed").exists())
            invalid = fixture.cli("discover", "--policy-ref", baseline,
                                  "--instruction-source", "../elsewhere.md", check=False)
            self.assertNotEqual(invalid.returncode, 0)
            self.assertIn("invalid repository-relative path", invalid.stderr)

    def test_a_required_verifier_without_a_case_report_is_noted(self):
        with tempfile.TemporaryDirectory() as folder:
            fixture = Fixture(folder)
            policy = (
                "schema_version = 1\n[delivery]\ntarget_ref = \"refs/heads/main\"\n"
                'required_verifiers = ["unit"]\nindependent_review = false\n'
                '[[verifications]]\nid = "unit"\nstage = "verify"\n'
                'argv = ["/bin/sh", "test.sh"]\ncriterion = "CONTRIBUTING.md"\n'
            )
            baseline = fixture.tree({
                ".haydn.toml": policy,
                "CONTRIBUTING.md": "Run /bin/sh test.sh.\n",
                "test.sh": "true\n",
            })
            result = discover(fixture, baseline)
            schema = json.loads(fixture.cli("schema", "discover-output").stdout)
            self.assertEqual(schema_errors(result, schema), [])
            warning, = result["warnings"]
            self.assertEqual((warning["code"], warning["verifier"], warning["severity"]),
                             ("case_report_unconfigured", "unit", "info"))
            self.assertIn("[verifications.case_report]", warning["fix"])

    def test_pinned_sources_and_scope(self):
        with tempfile.TemporaryDirectory() as folder:
            fixture = Fixture(folder)
            fixture.tree({
                "CONTRIBUTING.md": (
                    "# Complexity\nUse `make measure-complexity` and compare function scores.\n"
                    "\n```sh\n./service/bin/complexity --record\ntouch discovery-executed\n```\n"
                ),
                "Makefile": (
                    "define config\ncomplexity-hidden:\nendef\n"
                    "complexity-variable: PROFILE := debug\n"
                    "measure-complexity: compile\n\t./service/bin/complexity\n"
                    "COMPLEXITY_BIN := ./service/bin/complexity\n"
                ),
                "service/Taskfile.yaml": (
                    'version: "3"\nincludes:\n  tools: https://example.invalid/tools.yaml\n'
                    "tasks:\n  measure:\n    desc: Track cognitive complexity\n    dir: src\n    cmds: [./measure]\n"
                ),
                "service/justfile": "complexity-report source:\n  ./measure {{source}}\n",
                "service/package.json": (
                    '{"scripts": {\n "complexity:compare": "node measure.js",\n "complexity:invalid": false\n}}\n'
                ),
                "service/bin/complexity": "#!/bin/sh\ntouch discovery-executed\n",
                "service/src/data.txt": "source\n",
                "unrelated/package.json": '{"scripts":{"complexity-other":"run-unrelated"}}',
                ".github/workflows/checks.yml": (
                    "name: Checks\ndefaults:\n  run:\n    working-directory: unrelated\n"
                    "jobs:\n  test:\n    defaults:\n      run:\n        working-directory: service\n"
                    "    strategy:\n      matrix:\n        profile: [stable]\n"
                    "    steps:\n      - name: Check complexity\n        if: success()\n"
                    "        timeout-minutes: 2\n        run: |\n          npm run complexity:compare\n"
                    "      - name: Nested complexity\n        working-directory: service/src\n"
                    "        run: ./measure\n"
                    "      - name: Dynamic complexity\n"
                    "        working-directory: ${{ matrix.profile }}\n        run: ./measure\n"
                    "      - name: Other complexity\n        working-directory: unrelated\n        run: ./measure\n"
                    "  delegated-complexity:\n    uses: group/project/.github/workflows/complexity.yml@v1\n"
                ),
                ".github/workflows/duplicate.yml": "jobs: {}\njobs: {}\n",
                ".github/workflows/hidden/nested.yml": "jobs:\n  complexity:\n    steps:\n      - run: ./wrong\n",
            })
            fixture.git("update-index", "--chmod=+x", "service/bin/complexity")
            link = fixture.repo / ".github/workflows/symlink.yml"
            link.symlink_to("checks.yml")
            fixture.git("add", "--", ".github/workflows/symlink.yml")
            baseline = fixture.pinned(fixture.git("write-tree"))
            fixture.tree({"CONTRIBUTING.md": "# Complexity\nUse `make candidate-only`.\n"})

            result = discover(fixture, baseline, "--scope", "service/src", "--intent", "complexity")
            self.assertEqual(result["policy_tree"], baseline)
            self.assertEqual(result["verifications"], [])
            data = result["command_discovery"]
            candidates = data["candidates"]
            self.assertNotIn("candidate-only", json.dumps(candidates))
            self.assertNotIn("complexity-other", json.dumps(candidates))
            self.assertNotIn("complexity-hidden", json.dumps(candidates))
            self.assertNotIn("complexity-variable", json.dumps(candidates))
            self.assertNotIn("complexity:invalid", json.dumps(candidates))
            self.assertFalse(any("argv" in item for item in candidates))
            self.assertFalse((fixture.repo / "discovery-executed").exists())
            self.assertIn(
                ("instruction_example", "CONTRIBUTING.md", 2, "make measure-complexity"),
                [(item["kind"], item["path"], item["line"], item.get("command")) for item in candidates],
            )
            by_name = {item.get("name"): item for item in candidates}
            self.assertEqual(by_name["measure-complexity"]["line"], 5)
            self.assertEqual(by_name["measure"]["declared_directory"], "service/src")
            self.assertIn("recipe_parameters", by_name["complexity-report"]["unresolved"])
            self.assertEqual(by_name["complexity:compare"]["line"], 2)
            self.assertEqual(by_name["Check complexity"]["declared_directory"], "service")
            self.assertEqual(by_name["Check complexity"]["command"].strip(), "npm run complexity:compare")
            self.assertIn("ci_condition", by_name["Check complexity"]["unresolved"])
            self.assertIn("ci_matrix", by_name["Check complexity"]["unresolved"])
            self.assertEqual(by_name["Nested complexity"]["declared_directory"], "service/src")
            self.assertNotIn("declared_directory", by_name["Dynamic complexity"])
            self.assertNotIn("Other complexity", by_name)
            expected_kinds = {"instruction_example", "make_target", "just_recipe", "task_target",
                              "package_script", "ci_run_step", "ci_workflow_reference"}
            self.assertEqual({item["kind"] for item in candidates}, expected_kinds)
            self.assertEqual({gap["reason"] for gap in data["coverage_gaps"]},
                             {"invalid_or_unsupported_document", "task_includes_unresolved"})
            self.assertFalse(any("symlink" in item["path"] or "hidden/" in item["path"] for item in candidates))

            unscoped = discover(fixture, baseline, "--intent", "complexity")["command_discovery"]["candidates"]
            self.assertIn("tracked_executable", {item["kind"] for item in unscoped})

    def test_instruction_file_names_come_from_the_caller(self):
        with tempfile.TemporaryDirectory() as folder:
            fixture = Fixture(folder)
            baseline = fixture.tree({
                "TEAM.md": "# Verify\nUse `make verify-team`.\n",
                "src/TEAM.md": "# Verify\nUse `make verify-src`.\n",
                "Makefile": "verify-team:\n\ttrue\nverify-src:\n\ttrue\n",
            })
            plain = discover(fixture, baseline, "--intent", "verify")
            self.assertEqual(plain["policy_sources"], [])
            self.assertNotIn("TEAM.md", {item["path"] for item in plain["command_discovery"]["candidates"]})
            named = discover(fixture, baseline, "--intent", "verify", "--instruction-file", "TEAM.md")
            self.assertEqual(named["policy_sources"], ["TEAM.md", "src/TEAM.md"])
            self.assertIn("TEAM.md", {item["path"] for item in named["command_discovery"]["candidates"]})
            for bad in ("dir/TEAM.md", "..", ""):
                invalid = fixture.cli("discover", "--policy-ref", baseline,
                                      "--instruction-file", bad, check=False)
                self.assertNotEqual(invalid.returncode, 0, bad)
            opened = fixture.request(request("submit", input={
                "kind": "open", "repository": ".", "baseline": baseline, "policy_ref": baseline,
                "instruction_files": ["TEAM.md"],
            }))
            self.assertEqual(opened["disposition"], "accepted")
            status = fixture.request(request("inspect", run_id=opened["run_id"]))
            self.assertEqual(status["policy_sources"], ["TEAM.md", "src/TEAM.md"])

    def test_caps_and_invalid_query(self):
        with tempfile.TemporaryDirectory() as folder:
            fixture = Fixture(folder)
            baseline = fixture.tree({
                "Makefile": "".join(f"verify-{idx}:\n\t./existing\n" for idx in range(160)),
                "README.md": "x" * 65537,
            })
            data = discover(fixture, baseline, "--intent", "verify")["command_discovery"]
            self.assertEqual(len(data["candidates"]), 128)
            self.assertEqual(data["omitted_candidates"], 32)
            self.assertEqual(data["coverage_gaps"], [{"path": "README.md", "reason": "source_unavailable_or_over_limit"}])
            balanced = fixture.tree({
                "CONTRIBUTING.md": "# Verify\n\n" + "\n".join(f"Use `make verify-{idx}`." for idx in range(160)),
            })
            data = discover(fixture, balanced, "--intent", "verify")["command_discovery"]
            self.assertEqual({item["kind"] for item in data["candidates"]}, {"instruction_example", "make_target"})
            bad = fixture.cli("discover", "--policy-ref", baseline, "--intent=---", check=False)
            self.assertNotEqual(bad.returncode, 0)
            self.assertIn("invalid command discovery intent", bad.stderr)

    @unittest.skipUnless(os.environ.get("HAYDN_TEST_RUNNER"), "requires a local Docker runner")
    def test_ordinary_repo_candidates_use_existing_approval_path(self):
        runner = json.loads(os.environ["HAYDN_TEST_RUNNER"])
        for kind, path, criterion in (
            ("instruction_example", "scripts/columns.sh", "CONTRIBUTING.md"),
            ("ci_run_step", "checks/verify-order.sh", "src/CONTRIBUTING.md"),
        ):
            with self.subTest(kind=kind), tempfile.TemporaryDirectory(dir=Path.home()) as folder:
                fixture = Fixture(folder)
                source = criterion if kind == "instruction_example" else ".github/workflows/test.yml"
                invocation = f"/bin/sh {path}"
                demo_path = "checks/demo.sh"
                demo = f"/bin/sh {demo_path}"
                expected = "id,total" if kind == "instruction_example" else "total,id"
                reversed_order = ",".join(reversed(expected.split(",")))
                files = {
                    criterion: f"# Export verification\nPreserve the expected order {expected}.\n",
                    path: (
                        f"printf 'TAP version 13\\n1..1\\n'\n"
                        f'if test "$(cat src/header.csv)" = {expected}; then '
                        "printf 'ok 1 - export\\n'; else printf 'not ok 1 - export\\n'; exit 1; fi\n"
                    ),
                    demo_path: "printf 'TAP version 13\\n1..1\\nok 1 - demo\\n'\n",
                    "src/header.csv": reversed_order + "\n",
                }
                if kind == "instruction_example":
                    files[source] += f"Run `{invocation}` to verify the export.\n"
                    files[source] += f"The fixture demo `{demo}` covers only one illustration.\n"
                else:
                    files[source] = (
                        f"jobs:\n  test:\n    steps:\n      - name: Verify export\n        run: {invocation}\n"
                        f"      - name: Demo export\n        run: {demo}\n"
                    )
                baseline = fixture.tree(files)
                candidate = fixture.tree({"src/header.csv": expected + "\n"})
                discovery = discover(fixture, baseline, "--scope", "src/header.csv", "--intent", "export")
                self.assertEqual(discovery["verifications"], [])
                candidates = {item["command"]: item for item in discovery["command_discovery"]["candidates"]}
                self.assertEqual((candidates[invocation]["kind"], candidates[invocation]["path"]), (kind, source))
                self.assertEqual(candidates[demo]["path"], source)
                run = fixture.request(opening(baseline))["run_id"]
                for command, script, tree, exit_code, case in (
                    (demo, demo_path, baseline, 0, "missing"),
                    (invocation, path, baseline, 1, "failed"),
                    (invocation, path, candidate, 0, "passed"),
                ):
                    chosen = candidates[command]
                    state = fixture.request(request("inspect", run_id=run))
                    result = fixture.request(request(
                        "submit", run_id=run, expected_revision=state["revision"], input={
                            "kind": "propose", "source": chosen["path"], "subject": tree,
                            "binding": {
                                "id": "export", "stage": "verify", "argv": shlex.split(chosen["command"]),
                                "criterion": criterion, "case_report": {
                                    "format": "tap13", "required_cases": ["export"], "verifier_inputs": [script],
                                },
                            },
                        },
                    ))
                    self.assertEqual(result["disposition"], "reserved", result)
                    attempt = result["attempt_id"]
                    reserved = fixture.request(request("inspect", run_id=run))["attempts"][-1]
                    self.assertEqual(reserved["disposition"], "reserved")
                    self.assertIsNone(reserved["receipt"])
                    self.assertEqual(fixture.approve(run, attempt, runner)["disposition"], "approved")
                    fixture.request(request("launch", run_id=run, attempt_id=attempt), runner)
                    receipt = fixture.request(request("inspect", run_id=run))["attempts"][-1]["receipt"]
                    self.assertEqual(receipt["subject"], tree)
                    self.assertEqual(receipt["argv"], ["/bin/sh", script])
                    self.assertEqual(receipt["exit_code"], exit_code)
                    self.assertEqual(receipt["case_report"]["cases"][0]["disposition"], case)
                self.assertEqual((fixture.repo / "src/header.csv").read_text(), expected + "\n")


if __name__ == "__main__":
    unittest.main(verbosity=2)
