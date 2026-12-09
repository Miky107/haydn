"""evals/triggers.py reads the Skill calls out of a `claude -p` stream, and
evals/triggers.json covers every skill the model can load."""

import importlib.util
import json
from pathlib import Path
import shutil
import tempfile
import tomllib
import unittest

ROOT = Path(__file__).resolve().parent.parent
SPEC = importlib.util.spec_from_file_location("triggers", ROOT / "evals/triggers.py")
triggers = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(triggers)


def assistant(*blocks):
    return json.dumps({"type": "assistant", "message": {"content": list(blocks)}})


def tool(name, **arguments):
    return {"type": "tool_use", "name": name, "input": arguments}


class StreamTests(unittest.TestCase):
    def test_skill_calls_before_the_limit_are_read_and_the_rest_ignored(self):
        lines = [
            '{"type":"system","subtype":"init"}',
            "not json",
            assistant({"type": "text", "text": "Loading the playbook."}, tool("Skill", skill="haydn:build")),
            json.dumps({"type": "user", "message": {"content": [{"type": "tool_result", "content": "..."}]}}),
            assistant(tool("Skill", skill="haydn:bugfix"), tool("Read", file_path="app.py")),
            assistant(tool("Skill", skill="haydn:why")),
        ]
        self.assertEqual(triggers.skills_called(lines, 3), (["haydn:build", "haydn:bugfix"], True))
        self.assertEqual(triggers.skills_called(lines, 10), (["haydn:build", "haydn:bugfix", "haydn:why"], False))
        self.assertEqual(triggers.skills_called(lines, 1), (["haydn:build"], True))

    def test_a_stream_without_tool_calls_loads_nothing(self):
        lines = [assistant({"type": "text", "text": "The capital is Canberra."}),
                 json.dumps({"type": "result", "result": "The capital is Canberra."})]
        self.assertEqual(triggers.skills_called(lines, 3), ([], False))

    def test_malformed_events_do_not_count(self):
        lines = [json.dumps([1, 2]), json.dumps({"type": "assistant"}),
                 assistant("text", {"type": "tool_use", "name": "Skill", "input": None},
                           {"type": "tool_use", "name": "Skill", "input": {"skill": 7}})]
        self.assertEqual(triggers.skills_called(lines, 5), ([], False))

    def test_only_this_plugins_skill_of_that_name_counts(self):
        self.assertTrue(triggers.triggered(["haydn:impact"], "impact"))
        self.assertTrue(triggers.triggered(["impact"], "impact"))
        self.assertFalse(triggers.triggered(["other:impact"], "impact"))
        self.assertFalse(triggers.triggered(["haydn:impact-analysis", "haydn:how"], "impact"))
        self.assertFalse(triggers.triggered([], "impact"))


def omp_message(*blocks, role="assistant", model="deepseek-v4.1-flash"):
    return json.dumps({"type": "message_end", "message": {
        "role": role, "content": list(blocks), "provider": "ollama-cloud", "model": model}})


def call(name, **arguments):
    return {"type": "toolCall", "id": "t", "name": name, "arguments": arguments}


class OmpStreamTests(unittest.TestCase):
    def test_a_read_of_a_skill_before_the_limit_is_a_load(self):
        lines = [
            '{"type":"session","version":3}',
            "not json",
            omp_message(call("read", path="skill://build"), call("bash", command="ls")),
            json.dumps({"type": "tool_execution_start", "toolName": "read", "args": {"path": "skill://why"}}),
            omp_message(call("read", path="skill://bugfix/references/x.md"), call("read", path="app.py")),
            omp_message(call("read", path="/p/haydn/skills/how/SKILL.md")),
        ]
        self.assertEqual(triggers.omp_skills_called(lines, 3), (["build", "bugfix"], True))
        self.assertEqual(triggers.omp_skills_called(lines, 10), (["build", "bugfix", "how"], False))
        self.assertEqual(triggers.omp_skills_called(lines, 1), (["build"], True))

    def test_other_events_and_malformed_calls_do_not_count(self):
        lines = [json.dumps([1]), omp_message({"type": "text", "text": "hi"}),
                 omp_message(call("read", path=7), call("bash", path="skill://build"), "x",
                              {"type": "toolCall", "name": "read", "arguments": None}),
                 omp_message(call("read", path="skill://build"), role="user")]
        self.assertEqual(triggers.omp_skills_called(lines, 9), ([], False))

    def test_an_omp_load_is_this_plugins_skill_and_the_models_are_named(self):
        self.assertTrue(triggers.triggered(["impact"], "impact"))
        self.assertFalse(triggers.triggered(["f4ult"], "impact"))
        lines = [omp_message(call("read", path="skill://f4ult")), omp_message(call("bash", command="ls"), model="m2")]
        self.assertEqual(triggers.omp_models(lines), {"ollama-cloud/deepseek-v4.1-flash", "ollama-cloud/m2"})

    def test_a_session_without_an_answer_or_with_an_error_is_failed(self):
        self.assertTrue(triggers.omp_failed(['{"type":"session"}']))
        self.assertFalse(triggers.omp_failed([omp_message(call("bash", command="ls"))]))
        error = json.loads(omp_message({"type": "text", "text": ""}))
        error["message"]["stopReason"] = "error"
        self.assertTrue(triggers.omp_failed([json.dumps(error)]))

    def test_a_router_family_reads_skill_links_in_an_omp_package(self):
        root = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, root)
        for name in ("build", "bugfix", "how"):
            (root / "skills" / name).mkdir(parents=True)
            (root / "skills" / name / "SKILL.md").write_text("x")
        (root / "skills/build/SKILL.md").write_text("| fails | `skill://bugfix` |, `skill://ghost`")
        self.assertEqual(triggers.family("build", root), {"build", "bugfix"})


class SummaryTests(unittest.TestCase):
    def test_rates_thresholds_and_misses(self):
        report = triggers.summarize([
            ("how", "should", "where is X read", [True, True, True]),
            ("how", "should", "trace the request", [True, True, False]),
            ("how", "should_not", "why is X so", [False, False, False]),
            ("why", "should", "why is X so", [True, False, False]),
            ("why", "should_not", "where is X read", [True, False, False]),
        ])
        self.assertAlmostEqual(report["how"]["should_rate"], 5 / 6)
        self.assertEqual(report["how"]["should_not_rate"], 0)
        self.assertTrue(report["how"]["pass"])
        self.assertEqual(report["how"]["misses"],
                         [{"kind": "should", "query": "trace the request", "wrong": 1, "runs": 3}])
        self.assertFalse(report["why"]["pass"])
        self.assertEqual([m["kind"] for m in report["why"]["misses"]], ["should", "should_not"])

    def test_the_threshold_edges_pass(self):
        runs = [True] * 8 + [False] * 2
        report = triggers.summarize([("x", "should", "q", runs), ("x", "should_not", "n", [True] + [False] * 9)])
        self.assertTrue(report["x"]["pass"])


class FamilyTests(unittest.TestCase):
    def package(self, router_text):
        root = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, root)
        for name in ("build", "bugfix", "ship", "how"):
            (root / "skills" / name).mkdir(parents=True)
            (root / "skills" / name / "SKILL.md").write_text("x")
        (root / "skills/build/SKILL.md").write_text(router_text)
        return root

    def test_a_router_family_is_the_skills_its_packaged_text_names(self):
        package = self.package("Use `haydn:bugfix`, `haydn:ship` and `haydn:ghost`; `haydn-how` too.")
        self.assertEqual(triggers.family("build", package), {"build", "bugfix", "ship", "how"})

    def test_a_leaf_family_is_itself(self):
        package = self.package("`haydn:bugfix`")
        self.assertEqual(triggers.family("how", package), {"how"})

    def test_a_router_query_passes_on_any_family_member_and_a_leaf_needs_its_own(self):
        members = {"build", "bugfix"}
        self.assertTrue(triggers.triggered(["haydn:bugfix"], "build", members))
        self.assertFalse(triggers.triggered(["haydn:how"], "build", members))
        self.assertFalse(triggers.triggered(["haydn:bugfix"], "build"))

    def test_the_real_build_router_names_its_playbooks(self):
        members = triggers.family("build", ROOT / "plugin")
        self.assertLessEqual({"build", "bugfix", "feature", "refactor", "ship"}, members)

    def test_an_ambitious_goal_reaches_the_attempts_that_pursue_it_from_build(self):
        package = ROOT / "plugin"
        self.assertIn("red-green", triggers.family("build", package))
        text = (package / "skills/red-green/SKILL.md").read_text(encoding="utf-8")
        for attempt in ("arena", "parallel", "judo"):
            self.assertIn(f"haydn:{attempt}", text)
        cases = json.loads((ROOT / "evals/triggers.json").read_text(encoding="utf-8"))
        self.assertTrue(any("100X" in q and "property test" in q for q in cases["build"]["should"]))
        self.assertTrue(any("goal" in q for q in cases["red-green"]["should"]))


class MissRecordTests(unittest.TestCase):
    def test_a_miss_names_what_the_wrong_runs_loaded(self):
        report = triggers.summarize([
            ("review", "should", "audit this PR", [True, False, False],
             [["haydn:review"], ["code-review"], []]),
            ("review", "should_not", "plan a trip", [True, False],
             [["haydn:review", "haydn:how"], []]),
        ])
        should, should_not = report["review"]["misses"]
        self.assertEqual(should["loaded"], {"(none)": 1, "code-review": 1})
        self.assertEqual(should_not["loaded"], {"haydn:how": 1, "haydn:review": 1})

    def test_without_loaded_skills_a_miss_is_unchanged(self):
        report = triggers.summarize([("x", "should", "q", [False])])
        self.assertNotIn("loaded", report["x"]["misses"][0])


class CommandTests(unittest.TestCase):
    def test_isolated_and_real_environment_sessions(self):
        class Args:
            package, model, real_env, effort = Path("/pkg"), None, False, None
        argv = triggers.command("fix it", Args)
        self.assertNotIn("--effort", argv)
        self.assertEqual(argv[:3], ["claude", "-p", "fix it"])
        self.assertIn("--setting-sources", argv)
        self.assertEqual(argv[argv.index("--plugin-dir") + 1], "/pkg")
        self.assertEqual(json.loads(argv[argv.index("--settings") + 1]), {"enabledPlugins": {"haydn@haydn": False}})
        Args.real_env, Args.model, Args.effort = True, "sonnet", "low"
        argv = triggers.command("fix it", Args)
        self.assertEqual(argv[argv.index("--effort") + 1], "low")
        self.assertNotIn("--setting-sources", argv)
        self.assertEqual(argv[argv.index("--model") + 1], "sonnet")


class OmpCommandTests(unittest.TestCase):
    def test_the_package_is_loaded_and_the_overlay_hides_the_installed_copies(self):
        class Args:
            package, model, real_env, max_time = Path("/pkg"), None, True, 90
        argv = triggers.omp_command("fix it", Args, Path("/o.yml"))
        self.assertEqual(argv[:5], ["omp", "-p", "--mode", "json", "--no-session"])
        self.assertEqual(argv[argv.index("-e") + 1], "/pkg")
        self.assertEqual(argv[argv.index("--config") + 1], "/o.yml")
        self.assertEqual(argv[-1], "fix it")
        self.assertNotIn("--no-skills", argv)
        package = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, package)
        (package / "skills/build").mkdir(parents=True)
        Args.real_env, Args.model, Args.package = False, "m", package
        argv = triggers.omp_command("fix it", Args, Path("/o.yml"))
        self.assertIn("--no-skills", argv)
        self.assertNotIn("-e", argv)
        self.assertEqual(argv[argv.index("--skill") + 1], str(package / "skills/build"))
        self.assertEqual(argv[argv.index("--model") + 1], "m")

    def test_the_scratch_overlay_never_touches_the_users_configuration(self):
        directory = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, directory)
        repo = directory / "app"
        repo.mkdir()
        overlay = triggers.omp_overlay(directory, repo)
        self.assertEqual(json.loads((repo / ".omp/plugin-overrides.json").read_text()), {"disabled": ["haydn-omp"]})
        self.assertIn('"haydn-*"', overlay.read_text())
        self.assertEqual(overlay.parent, directory)


class CaseTests(unittest.TestCase):
    def test_every_model_visible_skill_has_should_and_near_miss_queries(self):
        cases = json.loads((ROOT / "evals/triggers.json").read_text(encoding="utf-8"))
        manifest = tomllib.loads((ROOT / "plugin/skills.toml").read_text())["skills"]
        visible = {name for name, entry in manifest.items() if entry["type"] != "internal"}
        self.assertEqual(set(cases), visible)
        for skill, entry in cases.items():
            self.assertEqual(set(entry), {"should", "should_not"}, skill)
            for kind in ("should", "should_not"):
                self.assertTrue(8 <= len(entry[kind]) <= 10, f"{skill} {kind}: {len(entry[kind])}")
                self.assertEqual(len(set(entry[kind])), len(entry[kind]), f"{skill} {kind} repeats a query")
            self.assertFalse(set(entry["should"]) & set(entry["should_not"]), skill)


if __name__ == "__main__":
    unittest.main()
