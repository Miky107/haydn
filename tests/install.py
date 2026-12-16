"""The installer and the skill wrapper put `haydn` on the user's PATH.

A fake release served over file:// stands in for GitHub: each version's
archive holds stub executables that report that version.
"""

import hashlib
import io
import os
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile
import unittest


SOURCE = Path(__file__).resolve().parent.parent / "plugin" / "scripts"
PLATFORM = {
    ("Darwin", "arm64"): "darwin_arm64", ("Darwin", "x86_64"): "darwin_amd64",
    ("Linux", "aarch64"): "linux_arm64", ("Linux", "x86_64"): "linux_amd64",
}[(os.uname().sysname, os.uname().machine)]
PLUGIN_VERSION = next(
    line.split('"')[1] for line in (SOURCE / "install.sh").read_text().splitlines()
    if line.startswith("HAYDN_VERSION="))


class InstallTests(unittest.TestCase):
    def setUp(self):
        # Haydn's container mounts /tmp noexec, while the fixtures run stub binaries.
        work = Path("/work")
        folder = tempfile.TemporaryDirectory(prefix="haydn-install-",
                                             dir=work if os.access(work, os.W_OK) else None)
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.home = self.root / "home"
        self.data = self.root / "data" / "haydn"
        self.bin = self.home / ".local" / "bin"
        self.release = self.root / "release"
        self.home.mkdir()
        self.calls = self.root / "calls"
        self.publish(PLUGIN_VERSION)

    def publish(self, version):
        """Add VERSION's archive to the fake release."""
        name = f"haydn_{version}_{PLATFORM}"
        archive = io.BytesIO()
        with tarfile.open(fileobj=archive, mode="w:gz") as tar:
            body = (f'#!/bin/sh\necho "$0 $*" >> "{self.calls}"\n'
                    f'[ "$1" = --version ] && echo "haydn {version}"\nexit 0\n').encode()
            info = tarfile.TarInfo(f"{name}/bin/haydn")
            info.mode, info.size = 0o755, len(body)
            tar.addfile(info, io.BytesIO(body))
        folder = self.release / f"v{version}"
        folder.mkdir(parents=True, exist_ok=True)
        (folder / f"{name}.tar.gz").write_bytes(archive.getvalue())
        digest = hashlib.sha256(archive.getvalue()).hexdigest()
        (folder / "SHA256SUMS").write_text(f"{digest}  {name}.tar.gz\n")

    def environment(self, path_has_bin=False, **extra):
        path = "/usr/bin:/bin:/usr/sbin:/sbin"
        environment = {
            "HOME": str(self.home), "HAYDN_HOME": str(self.data), "PATH":
            f"{self.bin}:{path}" if path_has_bin else path,
            "HAYDN_RELEASE_BASE": f"file://{self.release}", "TMPDIR": str(self.root),
        }
        environment.update(extra)
        return environment

    def install(self, *argv, **environment):
        return subprocess.run(
            ["sh", SOURCE / "install.sh", *argv], capture_output=True, text=True,
            env=self.environment(**environment), check=True, timeout=60)

    def plugin(self, version):
        """A plugin package at VERSION, laid out as hosts install it."""
        skill = self.root / f"plugin-{version}" / "skills" / "haydn" / "scripts"
        skill.mkdir(parents=True, exist_ok=True)
        for script in ("haydn", "install.sh"):
            text = (SOURCE / script).read_text().replace(
                f'HAYDN_VERSION="{PLUGIN_VERSION}"', f'HAYDN_VERSION="{version}"')
            (skill / script).write_text(text)
            (skill / script).chmod(0o755)
        return skill / "haydn"

    def wrapper(self, version, *argv, **environment):
        return subprocess.run(
            [self.plugin(version), *argv], capture_output=True, text=True,
            env=self.environment(**environment), check=True, timeout=60)

    def link(self):
        return self.bin / "haydn"

    def runs(self, link):
        return subprocess.run([link, "--version"], capture_output=True, text=True,
                              check=True).stdout.strip()

    def test_an_install_links_the_installed_version_into_the_xdg_bin_directory(self):
        installed = self.install("--quiet")
        executable = self.data / PLUGIN_VERSION / "bin" / "haydn"
        self.assertEqual(installed.stdout.strip(), str(executable))
        self.assertEqual(os.readlink(self.link()), str(executable))
        self.assertEqual(self.runs(self.link()), f"haydn {PLUGIN_VERSION}")
        # XDG_BIN_HOME chooses the directory.
        other = self.root / "xdg-bin"
        self.install("--quiet", XDG_BIN_HOME=str(other))
        self.assertEqual(os.readlink(other / "haydn"), str(executable))

    def cached(self, *versions):
        for version in versions:
            (self.data / version / "bin").mkdir(parents=True)
            (self.data / version / "bin" / "haydn").write_text("#!/bin/sh\n")

    def releases(self):
        return sorted(path.name for path in self.data.iterdir() if path.is_dir())

    def test_an_install_removes_releases_older_than_the_previous_one(self):
        self.cached("0.1.0", "0.2.0", "0.7.0")
        (self.data / "keys").mkdir()
        (self.data / ".0.1.0.4242").mkdir()
        os.utime(self.data / ".0.1.0.4242", (0, 0))
        self.install("--no-link")
        # This release, the previous one, and what is not a release at all; the staging
        # directory of a killed install is gone.
        self.assertEqual(self.releases(), sorted(["0.7.0", "keys", PLUGIN_VERSION]))
        self.assertFalse((self.data / ".0.1.0.4242").exists())
        self.assertTrue((self.data / PLUGIN_VERSION / "bin" / "haydn").is_file())

    def test_the_release_the_link_points_at_is_never_removed(self):
        self.cached("0.1.0", "0.2.0", "0.7.0")
        self.bin.mkdir(parents=True)
        os.symlink(self.data / "0.1.0" / "bin" / "haydn", self.link())
        self.install("--no-link")
        self.assertEqual(self.releases(), sorted(["0.1.0", "0.7.0", PLUGIN_VERSION]))

    def test_an_install_of_another_version_prunes_nothing(self):
        self.cached("0.1.0", "0.2.0", "0.7.0")
        self.publish("0.3.0")
        self.install("--no-link", "--version", "0.3.0")
        self.assertEqual(self.releases(), ["0.1.0", "0.2.0", "0.3.0", "0.7.0"])

    def test_the_wrapper_under_codex_keeps_only_the_current_trust_mark(self):
        codex = self.root / "codex-home"
        scripts = codex / "plugins" / "haydn" / "skills" / "haydn" / "scripts"
        scripts.mkdir(parents=True)
        for script in ("haydn", "install.sh"):
            (scripts / script).write_text((SOURCE / script).read_text())
            (scripts / script).chmod(0o755)
        stub = self.root / "stub-haydn"
        stub.write_text("#!/bin/sh\nexit 0\n")
        stub.chmod(0o755)
        self.data.mkdir(parents=True)
        for stale in ("codex-trusted-1", "codex-trusted-2"):
            (self.data / stale).write_text("")
        subprocess.run([scripts / "haydn", "--version"], capture_output=True, text=True, check=True,
                       env=self.environment(CODEX_HOME=str(codex), HAYDN_BIN=str(stub)), timeout=60)
        marks = [path.name for path in self.data.glob("codex-trusted-*")]
        self.assertEqual(len(marks), 1, marks)
        self.assertNotIn(marks[0], ("codex-trusted-1", "codex-trusted-2"))

    def test_the_wrapper_links_a_release_that_was_already_cached(self):
        self.install("--no-link")
        self.assertFalse(self.link().exists())
        ran = self.wrapper(PLUGIN_VERSION, "--version")
        self.assertEqual(ran.stdout.strip(), f"haydn {PLUGIN_VERSION}")
        self.assertEqual(os.readlink(self.link()),
                         str(self.data / PLUGIN_VERSION / "bin" / "haydn"))

    def test_a_new_plugin_version_re_points_the_link(self):
        self.install("--quiet")
        self.publish("9.9.9")
        # The wrapper downloads the new version and links it.
        self.assertEqual(self.wrapper("9.9.9", "--version").stdout.strip(), "haydn 9.9.9")
        self.assertEqual(os.readlink(self.link()), str(self.data / "9.9.9" / "bin" / "haydn"))
        self.assertEqual(self.runs(self.link()), "haydn 9.9.9")
        # The older plugin keeps its own binary without downgrading other hosts.
        self.assertEqual(self.wrapper(PLUGIN_VERSION, "--version").stdout.strip(), f"haydn {PLUGIN_VERSION}")
        self.assertEqual(self.runs(self.link()), "haydn 9.9.9")
        self.install("--quiet")
        self.assertEqual(self.runs(self.link()), "haydn 9.9.9")
        # An explicit link destination can select a specific version.
        self.install("--quiet", "--link", str(self.bin))
        self.assertEqual(self.runs(self.link()), f"haydn {PLUGIN_VERSION}")

    def test_the_opencode_install_includes_its_hook_and_preserves_other_plugins(self):
        filename = f"haydn-opencode_{PLUGIN_VERSION}.tar.gz"
        folder = self.release / f"v{PLUGIN_VERSION}"
        payload = b"export default {}"
        with tarfile.open(folder / filename, "w:gz") as archive:
            entry = tarfile.TarInfo("plugins/haydn.ts")
            entry.size = len(payload)
            archive.addfile(entry, io.BytesIO(payload))
        digest = hashlib.sha256((folder / filename).read_bytes()).hexdigest()
        with (folder / "SHA256SUMS").open("a") as sums:
            sums.write(f"{digest}  {filename}\n")
        config = self.home / ".config/opencode/plugins"
        config.mkdir(parents=True)
        (config / "another.ts").write_text("// existing plugin")
        self.install("--opencode")
        self.assertEqual((config / "haydn.ts").read_bytes(), payload)
        self.assertEqual((config / "another.ts").read_text(), "// existing plugin")

    def test_a_skill_the_release_no_longer_ships_is_removed_and_others_are_kept(self):
        filename = f"haydn-agents_{PLUGIN_VERSION}.tar.gz"
        folder = self.release / f"v{PLUGIN_VERSION}"
        payload = b"---\nname: haydn-build\n---\n"
        with tarfile.open(folder / filename, "w:gz") as archive:
            entry = tarfile.TarInfo("skills/haydn-build/SKILL.md")
            entry.size = len(payload)
            archive.addfile(entry, io.BytesIO(payload))
        digest = hashlib.sha256((folder / filename).read_bytes()).hexdigest()
        with (folder / "SHA256SUMS").open("a") as sums:
            sums.write(f"{digest}  {filename}\n")
        skills = self.home / ".agents/skills"
        for name in ("haydn-principle-old", "haydn-build", "other-tool"):
            (skills / name).mkdir(parents=True)
            (skills / name / "SKILL.md").write_text(f"old {name}")
        self.install("--agents")
        # A Haydn skill this release dropped goes; one it ships is replaced.
        self.assertFalse((skills / "haydn-principle-old").exists())
        self.assertEqual((skills / "haydn-build" / "SKILL.md").read_bytes(), payload)
        # What another tool installed stays.
        self.assertEqual((skills / "other-tool" / "SKILL.md").read_text(), "old other-tool")

    def test_a_haydn_that_is_not_haydns_link_is_left_in_place_with_one_warning(self):
        self.bin.mkdir(parents=True)
        own = self.root / "cargo" / "haydn"
        own.parent.mkdir()
        own.write_text("#!/bin/sh\necho dev build\n")
        for foreign in ("file", "symlink"):
            with self.subTest(foreign):
                self.link().unlink(missing_ok=True)
                shutil.rmtree(self.data, ignore_errors=True)
                if foreign == "file":
                    shutil.copy2(own, self.link())
                else:
                    self.link().symlink_to(own)
                before = self.link().read_bytes(), os.path.islink(self.link())
                first = self.install("--quiet")
                self.assertEqual(len(first.stderr.splitlines()), 1, first.stderr)
                self.assertIn(str(self.link()), first.stderr)
                self.assertIn("left it in place", first.stderr)
                second = self.wrapper(PLUGIN_VERSION, "--version")
                self.assertEqual(second.stderr, "")
                self.assertEqual((self.link().read_bytes(), os.path.islink(self.link())), before)
        # An explicit --link says so every time.
        explicit = self.install("--quiet", "--link", str(self.bin))
        self.assertIn("left it in place", explicit.stderr)
        self.assertEqual(os.readlink(self.link()), str(own))

    def test_no_link_and_haydn_no_link_link_nothing_and_link_dir_overrides(self):
        self.install("--quiet", "--no-link")
        self.install("--quiet", HAYDN_NO_LINK="1")
        self.wrapper(PLUGIN_VERSION, "--version", HAYDN_NO_LINK="1")
        self.assertFalse(os.path.lexists(self.link()))
        chosen = self.root / "chosen"
        self.install("--quiet", "--link", str(chosen))
        self.assertEqual(os.readlink(chosen / "haydn"),
                         str(self.data / PLUGIN_VERSION / "bin" / "haydn"))
        self.assertFalse(os.path.lexists(self.link()))

    def test_a_bin_directory_off_path_asks_nothing_of_anyone(self):
        first = self.install("--quiet")
        self.assertEqual(first.stderr, "")
        self.assertEqual(self.install("--quiet").stderr, "")
        self.assertEqual(self.wrapper(PLUGIN_VERSION, "--version").stderr, "")
        self.assertEqual(sorted(p.name for p in self.home.iterdir()), [".local"])
        quiet = self.root / "quiet"
        self.assertEqual(self.install("--quiet", "--link", str(quiet), path_has_bin=True,
                                      PATH=f"{quiet}:/usr/bin:/bin").stderr, "")

    def test_no_installer_text_asks_a_person_to_run_haydn(self):
        # The agent runs every command; the installer's words are for the agent (ADR 0083).
        banned = ("shell profile", "in a terminal", "by hand", "operator can run", "operator commands run",
                  "run it yourself", "your terminal")
        for name in ("install.sh", "haydn"):
            text = (SOURCE / name).read_text().lower()
            for phrase in banned:
                self.assertNotIn(phrase, text, f"{name}: {phrase}")
        self.assertNotIn("terminal", self.install("--quiet").stderr.lower())

    def test_a_hook_downloads_and_links_nothing(self):
        # Nothing installed: the hook allows without fetching anything.
        stop = self.wrapper(PLUGIN_VERSION, "hook", "stop")
        self.assertEqual(stop.stdout.strip(), '{"continue":true}')
        self.assertFalse(self.data.exists())
        # Installed but not linked: the hook runs and still links nothing.
        self.install("--no-link")
        self.wrapper(PLUGIN_VERSION, "hook", "session-start")
        self.assertFalse(os.path.lexists(self.link()))
        self.assertIn("hook session-start", self.calls.read_text())


if __name__ == "__main__":
    unittest.main()
