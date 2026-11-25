#!/usr/bin/env python3
"""Check the plugin source and the built packages without running a model.

    python3 scripts/validate-packages.py [--dist DIR]

Source checks always run. Package checks run for every host package found
under DIST (default: dist/).
"""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tomllib

ROOT = Path(__file__).resolve().parent.parent
SOURCE = ROOT / "plugin"
BINARIES = ("haydn", "haydn-structural", "haydn-complexity", "haydn-go-complexity")
PACKAGES = {
    "claude": "claude/haydn",
    "cursor": "cursor/haydn",
    "codex": "codex/plugins/haydn",
    "omp": "omp/haydn",
    "opencode": "opencode/.opencode",
    "agents": "agents/.agents",
}
MANIFESTS = ("plugin.json", ".claude-plugin/plugin.json", ".codex-plugin/plugin.json",
             ".cursor-plugin/plugin.json", "hosts/omp/package.json")
# Words that name a coding agent, a model vendor, or AI tooling. ADR 0051 keeps
# them out of the core; the plugin is the only place that knows about hosts.
# "Cursor" is matched only capitalized: tree-sitter's lowercase `cursor` is a
# syntax-tree walker, not the editor.
CORE_DENY = re.compile(
    r"(?i:\b(claude|anthropic|codex|openai|opencode|gemini|copilot|"
    r"llm|subagent|native[_-]role|AGENTS\.md|CLAUDE\.md)\b)|\bCursor\b")
# The hexagonal dependency rule (ADR 0052): only adapters and the composition
# roots (main.rs and the bin/ entry points) may name adapters or touch the
# filesystem, processes, the database, the environment, or a clock. The core
# reaches all of them through ports in coordinator/ports.rs,
# analysis/ports.rs, and repository.rs.
COMPOSITION = {"adapters", "bin", "main.rs"}
INFRASTRUCTURE = re.compile(
    r"\badapters::|\bstd::(process|fs|env|net)\b|\bCommand::new\b|\brusqlite\b|"
    r"\btempfile\b|\bSystemTime\b|\bInstant::now\b|\bthread::sleep\b")
SKILL_FIELDS = {"name", "description"}
NAME = re.compile(r"^[a-z0-9]+(?:-[a-z0-9]+)*$")
COMMAND = re.compile(r"scripts/haydn ([a-z][a-z-]*)(?: ([a-z]+))?")


def require(condition, message):
    if not condition:
        raise ValueError(message)


def frontmatter(path):
    text = path.read_text()
    require(text.startswith("---\n"), f"{path}: missing frontmatter")
    header, body = text[4:].split("\n---\n", 1)
    fields = {}
    for line in header.splitlines():
        if line and not line.startswith((" ", "\t")):
            key, value = line.split(":", 1)
            fields[key.strip()] = value.strip()
    return fields, body.strip()


def cli_commands(binary):
    """Subcommand names the executable accepts, read from its own help."""
    text = subprocess.run([binary, "--help"], capture_output=True, text=True).stdout
    commands = set()
    in_commands = False
    for line in text.splitlines():
        if line.strip().lower().startswith("commands:"):
            in_commands = True
            continue
        if in_commands:
            match = re.match(r"\s{2,}([a-z][a-z-]*)\s", line)
            if match:
                commands.add(match.group(1))
            elif line.strip() and not line.startswith(" "):
                in_commands = False
    return commands


def check_core():
    hits = []
    for path in sorted((ROOT / "src").rglob("*.rs")):
        for number, line in enumerate(path.read_text().splitlines(), 1):
            if CORE_DENY.search(line):
                hits.append(f"{path.relative_to(ROOT)}:{number}: {line.strip()}")
    require(not hits, "Core names a host or AI concept (ADR 0051):\n  " + "\n  ".join(hits))

    crossings = []
    for path in sorted((ROOT / "src").rglob("*.rs")):
        relative = path.relative_to(ROOT / "src")
        if relative.parts[0] in COMPOSITION or relative.as_posix() in COMPOSITION:
            continue
        for number, line in enumerate(path.read_text().splitlines(), 1):
            if INFRASTRUCTURE.search(line):
                crossings.append(f"src/{relative}:{number}: {line.strip()}")
    require(not crossings,
            "Core reaches past its ports (ADR 0052); move this into src/adapters:\n  "
            + "\n  ".join(crossings))


def check_source(binary):
    version = tomllib.loads((ROOT / "Cargo.toml").read_text())["package"]["version"]
    for manifest in MANIFESTS:
        data = json.loads((SOURCE / manifest).read_text())
        require(data.get("version") == version, f"{manifest} version {data.get('version')} != {version}")

    wrapper = (SOURCE / "scripts/haydn").read_text()
    wrapper_files = re.search(r'^INSTRUCTION_FILES="([^"]*)"', wrapper, re.M).group(1).split()
    template = (SOURCE / "references/coordinator.md").read_text()
    listed = re.search(r'"instruction_files":(\[[^\]]*\])', template)
    require(listed, "coordinator.md lacks an instruction_files list in the open template")
    require(json.loads(listed.group(1)) == wrapper_files,
            "coordinator.md instruction_files differ from the wrapper's INSTRUCTION_FILES")

    known = cli_commands(binary) if binary else set()
    for skill in sorted((SOURCE / "skills").iterdir()):
        entry = skill / "SKILL.md"
        require(entry.is_file(), f"{skill}: missing SKILL.md")
        fields, body = frontmatter(entry)
        require(set(fields) == SKILL_FIELDS, f"{entry}: frontmatter must be exactly {sorted(SKILL_FIELDS)}")
        require(fields["name"] == skill.name and NAME.match(skill.name), f"{entry}: name must match its directory")
        require(len(fields["description"]) <= 1024, f"{entry}: description is too long")
        require(len(body.splitlines()) <= 500, f"{entry}: body exceeds 500 lines")
        wrapper_link = skill / "scripts/haydn"
        require(wrapper_link.resolve() == (SOURCE / "scripts/haydn").resolve(), f"{skill}: scripts/haydn is not the shared wrapper")
        for path in [entry, *skill.glob("references/*.md")]:
            text = path.read_text()
            require("${CLAUDE_PLUGIN_ROOT}" not in text and "bin/haydn" not in text,
                    f"{path}: call the executable through scripts/haydn")
            for target in re.findall(r"\]\(([^\s)#]+)", text):
                if "://" not in target:
                    require((path.parent / target).exists(), f"{path}: broken link {target}")
            for command, operation in COMMAND.findall(text):
                if known:
                    require(command in known, f"{path}: unknown command `haydn {command}`")

    fields, body = frontmatter(SOURCE / "agents/reviewer.md")
    require(set(fields) == SKILL_FIELDS, "reviewer.md frontmatter must be exactly name and description")
    return version, body


def check_packages(dist, version, role):
    identities, found = {}, []
    for host, relative in PACKAGES.items():
        package = dist / relative
        if not package.is_dir():
            continue
        found.append(host)
        for name in BINARIES:
            binary = package / "libexec" / name
            require(binary.is_file() and os.access(binary, os.X_OK), f"{host} lacks libexec/{name}")
            with binary.open("rb") as payload:
                digest = hashlib.file_digest(payload, "sha256").hexdigest()
            require(identities.setdefault(name, digest) == digest, f"{name} differs in {host}")
        require(not (package / "bin").exists(), f"{host}: executables belong in libexec/, not bin/")
        for path in package.rglob("*"):
            require(not path.is_symlink(), f"{host}: package contains a symlink: {path}")
        skills = sorted(p for p in (package / "skills").iterdir() if p.is_dir())
        require(len(skills) == len(list((SOURCE / "skills").iterdir())), f"{host}: skill count differs")
        for skill in skills:
            fields, _ = frontmatter(skill / "SKILL.md")
            require(fields["name"] == skill.name, f"{host}: {skill.name} name differs from its directory")
            wrapper = skill / "scripts/haydn"
            observed = subprocess.run([wrapper, "--version"], capture_output=True, text=True,
                                      env={k: v for k, v in os.environ.items() if k != "HAYDN_BIN"}).stdout.strip()
            require(observed == f"haydn {version}", f"{host}: {skill.name} wrapper runs {observed!r}")
        for path in package.rglob("agents/haydn-reviewer.md"):
            require(frontmatter(path)[1] == role, f"{host}: reviewer role differs from agents/reviewer.md")
        for path in package.rglob("haydn-reviewer.toml"):
            instructions = tomllib.loads(path.read_text())["developer_instructions"]
            require(instructions.strip() == role, f"{host}: Codex reviewer role differs")
    return found


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--dist", default=str(ROOT / "dist"))
    parser.add_argument("--binary", default=str(ROOT / "target/release/haydn"),
                        help="executable used to read the command list")
    args = parser.parse_args()
    binary = args.binary if Path(args.binary).is_file() else None
    check_core()
    version, role = check_source(binary)
    found = check_packages(Path(args.dist), version, role)
    print(f"Verified the core boundary, the plugin source, and {len(found)} package(s): {', '.join(found) or 'none'}.")


if __name__ == "__main__":
    try:
        main()
    except ValueError as error:
        print(error, file=sys.stderr)
        sys.exit(1)
