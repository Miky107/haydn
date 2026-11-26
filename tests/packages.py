import json
from pathlib import Path
import subprocess
import tempfile
import unittest

from conformance import BINARY, Fixture, schema_errors

CRATES = "registry+https://github.com/rust-lang/crates.io-index"


def cargo_lock(*packages):
    blocks = ["version = 4\n"]
    for name, version, source, dependencies in packages:
        block = f'[[package]]\nname = "{name}"\nversion = "{version}"\n'
        if source:
            block += f'source = "{source}"\n'
        if source and source.startswith("registry+"):
            block += f'checksum = "sum-{name}-{version}"\n'
        if dependencies:
            block += "dependencies = [" + ", ".join(f'"{d}"' for d in dependencies) + "]\n"
        blocks.append(block)
    return "\n".join(blocks)


def npm_lock(packages):
    return json.dumps({"name": "web", "lockfileVersion": 3, "requires": True, "packages": packages}, indent=2)


class PackageTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.fixture = Fixture(Path(directory.name))
        self.schema = json.loads(self.fixture.cli("schema", "packages-output").stdout)

    def compare(self, baseline, candidate):
        result = subprocess.run(
            [BINARY, "packages", "--repo", ".", "--base", baseline, "--candidate", candidate],
            cwd=self.fixture.repo, capture_output=True, text=True, check=True, timeout=25,
        )
        report = json.loads(result.stdout)
        self.assertEqual(schema_errors(report, self.schema), [])
        return report

    def changes(self, report, file):
        return {change["name"]: change for change in report["changes"] if change["file"] == file}

    def gaps(self, report):
        return {(gap["kind"], gap.get("scope")) for gap in report["coverage"]}

    def test_cargo_transitive_upgrade_and_source_override_without_manifest_change(self):
        manifest = '[package]\nname = "app"\nversion = "0.1.0"\n'
        before = cargo_lock(
            ("app", "0.1.0", None, ["serde_json", "log"]),
            ("serde_json", "1.0.0", CRATES, ["itoa"]),
            ("itoa", "1.0.1", CRATES, []),
            ("log", "0.4.20", CRATES, []),
            ("old", "0.1.0", CRATES, []),
        )
        after = cargo_lock(
            ("app", "0.1.0", None, ["serde_json", "log"]),
            ("serde_json", "1.0.0", CRATES, ["itoa", "ryu"]),
            ("itoa", "1.0.11", CRATES, []),
            ("ryu", "1.0.0", CRATES, []),
            ("log", "0.4.20", "git+https://example.com/fork/log#abc", []),
        )
        baseline = self.fixture.tree({"Cargo.toml": manifest, "Cargo.lock": before})
        candidate = self.fixture.tree({"Cargo.lock": after})
        report = self.compare(baseline, candidate)
        self.assertEqual(report, self.compare(baseline, candidate))
        self.assertEqual((report["base"], report["candidate"]), (baseline, candidate))
        [lock] = report["files"]
        self.assertEqual(
            (lock["path"], lock["ecosystem"], lock["role"], lock["status"], lock["pairing"], lock["format"]),
            ("Cargo.lock", "cargo", "lockfile", "M", "lockfile_without_manifest", "cargo-lock"),
        )
        changes = self.changes(report, "Cargo.lock")
        self.assertEqual(
            {name: change["kind"] for name, change in changes.items()},
            {"itoa": "upgraded", "ryu": "added", "log": "source_changed", "old": "removed"},
        )
        itoa = changes["itoa"]
        self.assertEqual(itoa["path"], ["app", "serde_json", "itoa"])
        self.assertEqual((itoa["before"]["version"], itoa["after"]["version"]), ("1.0.1", "1.0.11"))
        self.assertEqual(itoa["after"]["integrity"], "sum-itoa-1.0.11")
        self.assertEqual(itoa["after"]["source"], CRATES)
        log = changes["log"]
        self.assertEqual(log["before"]["version"], log["after"]["version"])
        self.assertTrue(log["after"]["source"].startswith("git+"))
        self.assertNotIn("integrity", log["after"])
        self.assertNotIn("path", changes["old"])
        kinds = {kind for kind, _ in self.gaps(report)}
        self.assertLessEqual(
            {"installed_inventory_not_observed", "runtime_use_not_observed", "advisories_not_evaluated"},
            kinds,
        )

    def test_npm_roles_install_scripts_and_nested_locations(self):
        root = {"name": "web", "dependencies": {"left": "^1.0.0"}, "devDependencies": {"tap": "^1"}}
        before = npm_lock({
            "": root,
            "node_modules/left": {"version": "1.0.0", "resolved": "https://registry.npmjs.org/left/-/left-1.0.0.tgz",
                                  "integrity": "sha512-left1", "dependencies": {"pad": "^2"}},
            "node_modules/pad": {"version": "2.0.0", "dev": True, "integrity": "sha512-pad"},
            "node_modules/left/node_modules/pad": {"version": "1.0.0", "integrity": "sha512-pad1"},
        })
        after = npm_lock({
            "": root,
            "node_modules/left": {"version": "1.2.0", "resolved": "https://registry.npmjs.org/left/-/left-1.2.0.tgz",
                                  "integrity": "sha512-left2", "dependencies": {"pad": "^2", "native": "^3"}},
            "node_modules/pad": {"version": "2.0.0", "integrity": "sha512-pad"},
            "node_modules/native": {"version": "3.0.0", "hasInstallScript": True, "integrity": "sha512-native"},
        })
        manifest = json.dumps(root)
        baseline = self.fixture.tree({"web/package.json": manifest, "web/package-lock.json": before})
        candidate = self.fixture.tree({
            "web/package.json": manifest.replace("^1.0.0", "^1.2.0"), "web/package-lock.json": after,
        })
        report = self.compare(baseline, candidate)
        files = {entry["path"]: entry for entry in report["files"]}
        self.assertEqual(files["web/package.json"]["related"], ["web/package-lock.json"])
        self.assertEqual(files["web/package-lock.json"]["pairing"], "paired")
        by_location = {
            (change.get("after") or change["before"])["location"]: change for change in report["changes"]
        }
        self.assertEqual(
            {location: change["kind"] for location, change in by_location.items()},
            {"node_modules/left": "upgraded", "node_modules/pad": "role_changed",
             "node_modules/native": "added", "node_modules/left/node_modules/pad": "removed"},
        )
        pad = by_location["node_modules/pad"]
        self.assertEqual((pad["before"]["role"], pad["after"]["role"]), ("development", "production"))
        self.assertEqual(pad["path"], ["web", "left", "pad"])
        native = by_location["node_modules/native"]
        self.assertTrue(native["after"]["install_script"])
        self.assertEqual(native["path"], ["web", "left", "native"])
        self.assertIn(("install_script_not_observed", "native@3.0.0"), self.gaps(report))

    def test_go_requirements_replacements_and_checksums(self):
        module = "module example.com/app\n\ngo 1.22\n\nrequire (\n\tgolang.org/x/text TEXT\n\tgithub.com/a/b v1.0.0 // indirect\n)\n"
        sums = "golang.org/x/text v0.3.0 h1:old=\ngolang.org/x/text v0.3.0/go.mod h1:m=\n"
        baseline = self.fixture.tree({
            "go.mod": module.replace("TEXT", "v0.3.0"), "go.sum": sums,
            "tools/go.mod": "module example.com/tools\n", "tools/go.sum": "",
        })
        candidate = self.fixture.tree({
            "go.mod": module.replace("TEXT", "v0.3.0") + "replace github.com/a/b => github.com/fork/b v1.0.1\n",
            "go.sum": sums.replace("h1:old=", "h1:new=") + "github.com/fork/b v1.0.1 h1:fork=\n",
            "tools/go.sum": "golang.org/x/mod v0.1.0/go.mod h1:x=\n",
        })
        report = self.compare(baseline, candidate)
        files = {entry["path"]: entry for entry in report["files"]}
        self.assertEqual(files["go.sum"]["related"], ["go.mod"])
        self.assertEqual(files["tools/go.sum"]["pairing"], "lockfile_without_manifest")
        changes = self.changes(report, "go.mod")
        self.assertEqual(changes["golang.org/x/text"]["kind"], "integrity_changed")
        self.assertEqual(changes["golang.org/x/text"]["path"], ["example.com/app", "golang.org/x/text"])
        fork = changes["github.com/a/b"]
        self.assertEqual(fork["kind"], "source_changed")
        self.assertEqual(fork["after"]["source"], "github.com/fork/b@v1.0.1")
        self.assertEqual(fork["after"]["integrity"], "h1:fork=")
        self.assertEqual(fork["after"]["role"], "indirect")
        self.assertNotIn("path", fork)
        self.assertIn(("dependency_paths_unavailable", "go.mod"), self.gaps(report))
        self.assertEqual(self.changes(report, "tools/go.mod"), {})

    def test_python_locks_and_manifest_pairing(self):
        def uv(version):
            return (
                'version = 1\n\n[[package]]\nname = "svc"\nversion = "0.1.0"\nsource = { editable = "." }\n'
                'dependencies = [{ name = "httpx" }]\n\n[[package]]\nname = "httpx"\n'
                f'version = "{version}"\nsource = {{ registry = "https://pypi.org/simple" }}\n'
                f'sdist = {{ url = "https://x/httpx-{version}.tar.gz", hash = "sha256:{version}" }}\n'
            )

        def poetry(hash):
            return (
                '[[package]]\nname = "Flask"\nversion = "3.0.0"\ncategory = "main"\n'
                f'files = [{{ file = "flask-3.0.0.tar.gz", hash = "sha256:{hash}" }}]\n'
            )

        baseline = self.fixture.tree({
            "svc/pyproject.toml": "[project]\nname = 'svc'\n", "svc/uv.lock": uv("0.27.0"),
            "web/poetry.lock": poetry("a"), "web/pyproject.toml": "[tool.poetry]\n",
            "lib/Cargo.toml": "[package]\nname = 'lib'\n",
        })
        candidate = self.fixture.tree({
            "svc/uv.lock": uv("0.26.0"), "web/poetry.lock": poetry("b"),
            "web/pyproject.toml": "[tool.poetry]\nname = 'web'\n",
            "lib/Cargo.toml": "[package]\nname = 'lib'\nversion = '1.0.0'\n",
            "svc/README.md": "unrelated\n",
        })
        report = self.compare(baseline, candidate)
        pairing = {entry["path"]: entry["pairing"] for entry in report["files"]}
        self.assertEqual(pairing, {
            "lib/Cargo.toml": "no_lockfile", "svc/uv.lock": "lockfile_without_manifest",
            "web/poetry.lock": "paired", "web/pyproject.toml": "paired",
        })
        httpx = self.changes(report, "svc/uv.lock")["httpx"]
        self.assertEqual(httpx["kind"], "downgraded")
        self.assertEqual(httpx["path"], ["svc", "httpx"])
        self.assertEqual(httpx["after"]["integrity"], "sha256:0.26.0")
        flask = self.changes(report, "web/poetry.lock")["flask"]
        self.assertEqual((flask["kind"], flask["after"]["role"]), ("integrity_changed", "production"))
        self.assertNotIn("source", flask["after"], "the default index stays unestablished")

    def test_requirements_pins_compare_selections_and_report_unpinned_lines(self):
        baseline = self.fixture.tree({
            "requirements.txt": "Flask==3.0.0 \\\n    --hash=sha256:a\nidna==3.6\nold-lib==1.0\n",
            "requirements-dev.txt": "pytest==8.0.0\n",
        })
        candidate = self.fixture.tree({
            "requirements.txt": "flask==3.0.0 \\\n    --hash=sha256:b\nidna==3.4  # via requests\nrequests>=2\n",
            "requirements-dev.txt": "pytest==8.1.0\n-r requirements.txt\n",
            "pyproject.toml": "[project]\nname = 'app'\n",
        })
        report = self.compare(baseline, candidate)
        files = {entry["path"]: (entry["role"], entry["pairing"], entry.get("format")) for entry in report["files"]}
        self.assertEqual(files, {
            "requirements.txt": ("lockfile", "paired", "requirements-pins"),
            "requirements-dev.txt": ("lockfile", "paired", "requirements-pins"),
            "pyproject.toml": ("manifest", "paired", None),
        })
        kinds = {(change["file"], change["name"]): change["kind"] for change in report["changes"]}
        self.assertEqual(kinds, {
            ("requirements.txt", "flask"): "integrity_changed",
            ("requirements.txt", "idna"): "downgraded",
            ("requirements.txt", "old-lib"): "removed",
            ("requirements-dev.txt", "pytest"): "upgraded",
        })
        self.assertNotIn("path", report["changes"][0])
        gaps = self.gaps(report)
        self.assertIn(("unpinned_requirements", "requirements.txt"), gaps)
        self.assertNotIn(("unpinned_requirements", "requirements-dev.txt"), gaps)
        self.assertIn(("dependency_paths_unavailable", "requirements.txt"), gaps)
        unpinned, = [gap for gap in report["coverage"] if gap["kind"] == "unpinned_requirements"]
        self.assertTrue(unpinned["detail"].endswith(": requests>=2"))

    def test_julia_manifest_selections_with_project_roots(self):
        def manifest(json_version, parsers):
            return (
                'julia_version = "1.11.1"\nmanifest_format = "2.0"\n\n'
                f'[[deps.JSON]]\ndeps = ["Dates", "Parsers"]\ngit-tree-sha1 = "j{json_version}"\n'
                f'uuid = "682c06a0-de6a-54ab-a142-c8b1cf79cde6"\nversion = "{json_version}"\n\n'
                f'[[deps.Parsers]]\ngit-tree-sha1 = "p"\nuuid = "69de0a69-1ddd-5017-9359-2bf0b02dc9f0"\n{parsers}\n'
                '[[deps.Dates]]\nuuid = "ade2ca70-3891-5945-98fb-dc099432e06a"\n'
            )

        project = 'name = "App"\nuuid = "1"\n\n[deps]\nJSON = "682c06a0-de6a-54ab-a142-c8b1cf79cde6"\n'
        baseline = self.fixture.tree({
            "Project.toml": project, "Manifest.toml": manifest("0.21.3", 'version = "2.8.0"\n'),
            "old/Manifest.toml": '[[JSON]]\nversion = "0.21.3"\n',
        })
        candidate = self.fixture.tree({
            "Project.toml": project, "Manifest.toml": manifest(
                "0.21.4", 'version = "2.8.0"\nrepo-url = "https://github.com/me/Parsers.jl"\nrepo-rev = "fix"\n'),
            "old/Manifest.toml": '[[JSON]]\nversion = "0.21.4"\n',
        })
        report = self.compare(baseline, candidate)
        files = {entry["path"]: entry for entry in report["files"]}
        self.assertEqual((files["Manifest.toml"]["ecosystem"], files["Manifest.toml"]["format"]),
                         ("julia", "julia-manifest-v2"))
        self.assertEqual(files["Manifest.toml"]["pairing"], "lockfile_without_manifest")
        changes = self.changes(report, "Manifest.toml")
        self.assertEqual(set(changes), {"JSON", "Parsers"})
        self.assertEqual(changes["JSON"]["kind"], "upgraded")
        self.assertEqual(changes["JSON"]["after"]["integrity"], "j0.21.4")
        self.assertEqual(changes["JSON"]["path"], ["App", "JSON"])
        self.assertEqual(changes["Parsers"]["kind"], "source_changed")
        self.assertEqual(changes["Parsers"]["after"]["source"], "git+https://github.com/me/Parsers.jl#fix")
        self.assertEqual(changes["Parsers"]["path"], ["App", "JSON", "Parsers"])
        self.assertIn(("unreadable", "old/Manifest.toml"), self.gaps(report))
        self.assertNotIn("dependency_paths_unavailable", {kind for kind, _ in self.gaps(report)})

    def test_yarn_classic_and_berry_selections_with_manifest_roles(self):
        manifest = json.dumps({"name": "web", "dependencies": {"left": "^1"}, "devDependencies": {"tap": "^1"}})

        def classic(left):
            return (
                "# yarn lockfile v1\n\n\n"
                f'left@^1:\n  version "{left}"\n  resolved "https://r/left-{left}.tgz"\n'
                f'  integrity sha512-left{left}\n  dependencies:\n    pad "^2"\n\n'
                'pad@^2:\n  version "2.0.0"\n  integrity sha512-pad\n\n'
                'tap@^1:\n  version "1.0.0"\n'
            )

        def berry(pad):
            return (
                "__metadata:\n  version: 8\n  cacheKey: 10\n\n"
                '"left@npm:^1":\n  version: 1.0.0\n  resolution: "left@npm:1.0.0"\n'
                '  dependencies:\n    pad: "npm:^2"\n  checksum: 10c0/left\n  linkType: hard\n\n'
                f'"pad@npm:^2":\n  version: 2.0.0\n  resolution: "pad@{pad}"\n  linkType: hard\n\n'
                '"app@workspace:.":\n  version: 0.0.0-use.local\n  resolution: "app@workspace:."\n'
                '  dependencies:\n    left: "npm:^1"\n  linkType: soft\n'
            )

        baseline = self.fixture.tree({
            "web/package.json": manifest, "web/yarn.lock": classic("1.0.0"),
            "app/yarn.lock": berry("npm:2.0.0"),
        })
        candidate = self.fixture.tree({
            "web/yarn.lock": classic("1.1.0").replace("pad@^2:", '"pad@^2", "pad@^2.0":'),
            "app/yarn.lock": berry("https://example.com/pad-2.0.0.tgz"),
        })
        report = self.compare(baseline, candidate)
        files = {entry["path"]: entry for entry in report["files"]}
        self.assertEqual(files["web/yarn.lock"]["format"], "yarn-lock-v1-berry")
        web = self.changes(report, "web/yarn.lock")
        self.assertEqual({name: change["kind"] for name, change in web.items()}, {"left": "upgraded"})
        self.assertEqual(web["left"]["path"], ["web", "left"])
        self.assertEqual(web["left"]["after"]["role"], "production")
        self.assertEqual(web["left"]["after"]["integrity"], "sha512-left1.1.0")
        app = self.changes(report, "app/yarn.lock")
        self.assertEqual(app["pad"]["kind"], "source_changed")
        self.assertNotIn("source", app["pad"]["before"], "the default registry stays unestablished")
        self.assertEqual(app["pad"]["after"]["source"], "https://example.com/pad-2.0.0.tgz")
        self.assertEqual(app["pad"]["path"], ["app", "left", "pad"])

    def test_pnpm_importers_snapshots_and_build_scripts(self):
        def v9(left):
            return (
                "lockfileVersion: '9.0'\n\nimporters:\n\n  .:\n    dependencies:\n"
                f"      left:\n        specifier: ^1\n        version: {left}\n"
                "    devDependencies:\n      tap:\n        specifier: ^1\n        version: 1.0.0\n\n"
                f"packages:\n\n  left@{left}:\n    resolution: {{integrity: sha512-left{left}}}\n\n"
                "  pad@2.0.0:\n    resolution: {integrity: sha512-pad}\n\n"
                "  tap@1.0.0:\n    resolution: {integrity: sha512-tap}\n\n"
                f"snapshots:\n\n  left@{left}:\n    dependencies:\n      pad: 2.0.0\n\n"
                "  pad@2.0.0: {}\n\n  tap@1.0.0:\n    dependencies:\n      pad: 2.0.0\n"
            )

        def v6(version, build):
            return (
                "lockfileVersion: '6.0'\n\ndependencies:\n  native:\n"
                f"    specifier: ^3\n    version: {version}\n\npackages:\n\n"
                f"  /native@{version}:\n    resolution: {{integrity: sha512-native}}\n"
                f"    requiresBuild: {build}\n    dev: false\n"
            )

        baseline = self.fixture.tree({
            "ui/package.json": json.dumps({"name": "ui"}), "ui/pnpm-lock.yaml": v9("1.0.0"),
            "cli/pnpm-lock.yaml": v6("3.0.0", "false"),
        })
        candidate = self.fixture.tree({
            "ui/pnpm-lock.yaml": v9("0.9.0"), "cli/pnpm-lock.yaml": v6("3.1.0", "true"),
        })
        report = self.compare(baseline, candidate)
        files = {entry["path"]: entry for entry in report["files"]}
        self.assertEqual(files["ui/pnpm-lock.yaml"]["format"], "pnpm-lock-v6-v9")
        ui = self.changes(report, "ui/pnpm-lock.yaml")
        self.assertEqual({name: change["kind"] for name, change in ui.items()}, {"left": "downgraded"})
        self.assertEqual(ui["left"]["path"], ["ui", "left"])
        self.assertEqual(ui["left"]["after"]["role"], "production")
        native = self.changes(report, "cli/pnpm-lock.yaml")["native"]
        self.assertEqual(native["kind"], "upgraded")
        self.assertEqual(native["path"], [".", "native"])
        self.assertTrue(native["after"]["install_script"])
        self.assertIn(("install_script_not_observed", "native@3.1.0"), self.gaps(report))

    def test_unsupported_and_unreadable_lockfiles_are_coverage_gaps(self):
        baseline = self.fixture.tree({
            "a/bun.lock": "{}\n", "b/package-lock.json": npm_lock({}),
            "c/package-lock.json": json.dumps({"lockfileVersion": 1, "dependencies": {}}),
            "Cargo.toml": "[package]\n", "Cargo.lock": cargo_lock(),
        })
        candidate = self.fixture.tree({
            "a/bun.lock": '{"lockfileVersion": 1}\n', "b/package-lock.json": '{"lockfileVersion": 3, "packages": ',
            "c/package-lock.json": json.dumps({"lockfileVersion": 1, "dependencies": {"x": {}}}),
            "Cargo.toml": "[package]\nname = 'x'\n",
            "d/yarn.lock": "left@^1:\n", "e/pnpm-lock.yaml": "lockfileVersion: 5.4\n",
        })
        report = self.compare(baseline, candidate)
        self.assertEqual(report["changes"], [])
        gaps = self.gaps(report)
        self.assertIn(("unsupported_format", "a/bun.lock"), gaps)
        self.assertIn(("unreadable", "d/yarn.lock"), gaps)
        self.assertIn(("unreadable", "e/pnpm-lock.yaml"), gaps)
        self.assertIn(("unreadable", "b/package-lock.json"), gaps)
        self.assertIn(("unreadable", "c/package-lock.json"), gaps)
        self.assertNotIn("installed_inventory_not_observed", {kind for kind, _ in gaps})
        files = {entry["path"]: entry for entry in report["files"]}
        self.assertNotIn("format", files["a/bun.lock"])
        self.assertEqual(files["Cargo.toml"]["pairing"], "manifest_without_lockfile")
        self.assertEqual(self.compare(candidate, candidate)["files"], [])


if __name__ == "__main__":
    unittest.main()
