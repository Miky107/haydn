"""Every file-system error names its path (PROD L643: "File exists (os error 17)", no path).

`std::fs` errors carry no path, so the adapters and the binary call the
`pathfs` module, whose errors do (crates/haydn-adapters-system/src/pathfs.rs).
This reads the sources: outside that module and the tests, no code may call
the `std::fs` functions it wraps, `File::open`/`File::create`, or open a
`OpenOptions` or `DirBuilder` itself.
"""

from pathlib import Path
import re
import subprocess
import tempfile
import unittest

from conformance import BINARY

ROOT = Path(__file__).resolve().parent.parent
FUNCTIONS = (
    "read_to_string|read_dir|read_link|read|write|create_dir_all|create_dir|remove_file|"
    "remove_dir_all|remove_dir|rename|copy|set_permissions|canonicalize|symlink_metadata|"
    "metadata|hard_link|symlink"
)
BARE = re.compile(
    rf"(?<![\w:])(?:std::(?:os::unix::)?)?fs::(?:{FUNCTIONS})\b\s*\("
    r"|(?<![\w])(?:std::fs::|fs::)?File::(?:open|create)\("
)
# `.open(PATH)` or `.create(PATH)` ending a chain that began with these builders.
CHAIN = re.compile(r"\.(?:open|create)\((?!true|false)")
BUILDER = re.compile(r"OpenOptions|DirBuilder|\bprivate\(\)")


def production(source):
    """The lines before the test module, which may call `std::fs` freely."""
    lines = []
    for line in source.splitlines():
        if line.strip() == "#[cfg(test)]":
            break
        lines.append(line)
    return lines


class FsErrorTests(unittest.TestCase):
    def test_no_code_outside_pathfs_calls_a_pathless_std_fs_function(self):
        offenders = []
        for crate in sorted((ROOT / "crates").glob("haydn-*")):
            if crate.name == "haydn-core":
                continue  # the core touches no file (ADR 0052); validate-packages holds that
            for path in sorted((crate / "src").rglob("*.rs")):
                if path.name in ("pathfs.rs", "tests.rs") or "tests" in path.parts:
                    continue
                lines = production(path.read_text())
                for number, line in enumerate(lines, 1):
                    code = line.split("//", 1)[0]
                    chained = CHAIN.search(code) and any(BUILDER.search(before) for before in lines[max(0, number - 9):number])
                    if BARE.search(code) or chained:
                        offenders.append(f"{path.relative_to(ROOT)}:{number}: {line.strip()}")
        self.assertEqual(offenders, [], "call haydn_adapters_system::pathfs, whose errors name the path")

    def test_a_missing_file_is_named_by_the_binary(self):
        with tempfile.TemporaryDirectory() as folder:
            missing = Path(folder) / "no" / "doc.md"
            result = subprocess.run([BINARY, "text", "check", missing], capture_output=True, text=True, timeout=30)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(f"{missing}: No such file or directory", result.stderr)


if __name__ == "__main__":
    unittest.main()
