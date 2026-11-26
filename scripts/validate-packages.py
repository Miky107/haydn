#!/usr/bin/env python3
"""Check the plugin source and the built packages without running a model.

    python3 scripts/validate-packages.py [--dist DIR] [--marketplace DIR]

Source checks always run. Package checks run for every host package found
under DIST (default: dist/). A package either bundles the executables in
libexec/ or carries none and downloads its release on first use. With
--marketplace, the tree built by `package.py marketplace` is checked against
the root catalogs that point at it.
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
# roots (the binaries) may name adapters or touch the filesystem, processes,
# the database, the environment, or a clock. The core crates reach all of
# them through ports in coordinator/ports.rs, haydn-analysis's ports.rs, and
# repository.rs, so no file in them is exempt.
CORE_CRATES = ("haydn-core", "haydn-analysis")
INFRASTRUCTURE = re.compile(
    r"\badapters::|\bstd::(process|fs|env|net)\b|\bCommand::new\b|\brusqlite\b|"
    r"\btempfile\b|\bSystemTime\b|\bInstant::now\b|\bthread::sleep\b")
# The same rule at crate level: the core crates may depend only inward, never
# on an adapter, the CLI, or a crate that reaches the database, temporary
# files, or randomness. Adapters may not depend on the CLI.
CORE_ALLOWED_HAYDN = {"haydn-analysis": set(), "haydn-core": {"haydn-analysis"}}
CORE_DENIED_CRATES = {"rusqlite", "tempfile", "sha1", "clap"}
CORE_DENIED_FEATURES = {"uuid": {"v4", "fast-rng"}}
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
    sources = sorted(ROOT.glob("crates/*/src/**/*.rs"))
    for path in sources:
        for number, line in enumerate(path.read_text().splitlines(), 1):
            if CORE_DENY.search(line):
                hits.append(f"{path.relative_to(ROOT)}:{number}: {line.strip()}")
    require(not hits, "Core names a host or AI concept (ADR 0051):\n  " + "\n  ".join(hits))

    crossings = []
    for crate in CORE_CRATES:
        for path in sorted((ROOT / "crates" / crate).rglob("*.rs")):
            for number, line in enumerate(path.read_text().splitlines(), 1):
                if INFRASTRUCTURE.search(line):
                    crossings.append(f"{path.relative_to(ROOT)}:{number}: {line.strip()}")
    require(not crossings,
            "Core reaches past its ports (ADR 0052); move this into an adapter:\n  "
            + "\n  ".join(crossings))

    edges = []
    for manifest in sorted(ROOT.glob("crates/*/Cargo.toml")):
        crate = manifest.parent.name
        data = tomllib.loads(manifest.read_text())
        require(data["package"]["name"] == crate,
                f"{manifest.relative_to(ROOT)}: package name differs from its directory")
        for table in ("dependencies", "dev-dependencies", "build-dependencies"):
            for name, spec in data.get(table, {}).items():
                features = set(spec.get("features", [])) if isinstance(spec, dict) else set()
                if crate in CORE_ALLOWED_HAYDN:
                    if name.startswith("haydn-") and name not in CORE_ALLOWED_HAYDN[crate]:
                        edges.append(f"{crate} -> {name}")
                    if name in CORE_DENIED_CRATES:
                        edges.append(f"{crate} -> {name}")
                    if features & CORE_DENIED_FEATURES.get(name, set()):
                        edges.append(f"{crate} -> {name} {sorted(features)}")
                elif name == "haydn-cli":
                    edges.append(f"{crate} -> {name}")
    require(not edges,
            "Crate dependency points outward (ADR 0052); move this into an adapter:\n  "
            + "\n  ".join(edges))


def check_source(binary):
    version = tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]["package"]["version"]
    for manifest in MANIFESTS:
        data = json.loads((SOURCE / manifest).read_text())
        require(data.get("version") == version, f"{manifest} version {data.get('version')} != {version}")

    for script in ("scripts/haydn", "scripts/install.sh"):
        declared = re.search(r'^HAYDN_VERSION="([^"]*)"', (SOURCE / script).read_text(), re.M)
        require(declared and declared.group(1) == version, f"{script} HAYDN_VERSION != {version}")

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
        installer = skill / "scripts/install.sh"
        require(installer.resolve() == (SOURCE / "scripts/install.sh").resolve(),
                f"{skill}: scripts/install.sh is not the shared installer")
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

    fallback = (SOURCE / "AGENTS.md").read_text()
    for command in re.findall(r"`haydn ([a-z][a-z-]*)", fallback):
        if known:
            require(command in known, f"plugin/AGENTS.md: unknown command `haydn {command}`")
    require("`haydn version --json`" in fallback, "plugin/AGENTS.md must point at `haydn version --json`")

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
        check_package(host, package, version, role, identities)
    return found


def check_package(host, package, version, role, identities):
    bundled = (package / "libexec").is_dir()
    for name in BINARIES if bundled else ():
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
        for script in ("haydn", "install.sh"):
            path = skill / "scripts" / script
            require(os.access(path, os.X_OK), f"{host}: {skill.name}/scripts/{script} is not executable")
        sums = skill / "scripts/SHA256SUMS"
        if sums.exists():
            for line in sums.read_text().splitlines():
                require(re.fullmatch(r"[0-9a-f]{64}  \*?haydn_[0-9.]+_(darwin|linux)_(arm64|amd64)\.tar\.gz", line),
                        f"{host}: {skill.name}/scripts/SHA256SUMS has a malformed line: {line}")
        if not bundled:
            continue
        wrapper = skill / "scripts/haydn"
        observed = subprocess.run([wrapper, "--version"], capture_output=True, text=True,
                                  env={k: v for k, v in os.environ.items() if k != "HAYDN_BIN"}).stdout.strip()
        require(observed == f"haydn {version}", f"{host}: {skill.name} wrapper runs {observed!r}")
    for path in package.rglob("agents/haydn-reviewer.md"):
        require(frontmatter(path)[1] == role, f"{host}: reviewer role differs from agents/reviewer.md")
    for path in package.rglob("haydn-reviewer.toml"):
        instructions = tomllib.loads(path.read_text())["developer_instructions"]
        require(instructions.strip() == role, f"{host}: Codex reviewer role differs")


def load(path):
    require(path.is_file(), f"missing {path}")
    return json.loads(path.read_text())


def check_marketplace(tree, version, role):
    """The marketplace branch tree, and the root catalogs that point into it."""
    identities = {}
    for family, catalog in (("claude", ".claude-plugin/marketplace.json"),
                            ("cursor", ".cursor-plugin/marketplace.json"),
                            ("codex", ".agents/plugins/marketplace.json")):
        data = load(tree / catalog)
        require(data["name"] == "haydn", f"{catalog}: marketplace name must be haydn")
        (entry,) = data["plugins"]
        source = entry["source"]
        path = source["path"] if isinstance(source, dict) else source
        require(path == f"./plugins/{family}", f"{catalog}: source {path} != ./plugins/{family}")
        package = tree / path
        manifest = {"claude": ".claude-plugin/plugin.json", "cursor": ".cursor-plugin/plugin.json",
                    "codex": ".codex-plugin/plugin.json"}[family]
        require(load(package / manifest)["version"] == version, f"{family}: {manifest} version != {version}")
        require(not (package / "libexec").exists(), f"{family}: marketplace packages carry no executables")
        check_package(family, package, version, role, identities)
    omp = tree / "plugins/claude"
    for name in ("plugin.json", "package.json", "index.ts"):
        require((omp / name).is_file(), f"plugins/claude lacks {name} for Oh My Pi")
    require(load(omp / "package.json")["version"] == version, "plugins/claude/package.json version differs")

    for catalog, url in ((".claude-plugin/marketplace.json", "miguelcsx/haydn"),
                         (".agents/plugins/marketplace.json", "https://github.com/miguelcsx/haydn.git")):
        (entry,) = load(ROOT / catalog)["plugins"]
        source = entry["source"]
        require(source.get("source") == "git-subdir" and source.get("url") == url
                and source.get("ref") == "marketplace", f"{catalog}: must point at the marketplace branch")
        require((tree / source["path"]).is_dir(), f"{catalog}: {source['path']} is not in the marketplace tree")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--dist", default=str(ROOT / "dist"))
    parser.add_argument("--marketplace", help="tree built by `package.py marketplace`")
    parser.add_argument("--binary", default=str(ROOT / "target/release/haydn"),
                        help="executable used to read the command list")
    args = parser.parse_args()
    binary = args.binary if Path(args.binary).is_file() else None
    check_core()
    version, role = check_source(binary)
    found = check_packages(Path(args.dist), version, role)
    if args.marketplace:
        check_marketplace(Path(args.marketplace), version, role)
        found.append("marketplace")
    print(f"Verified the core boundary, the plugin source, and {len(found)} package(s): {', '.join(found) or 'none'}.")


if __name__ == "__main__":
    try:
        main()
    except ValueError as error:
        print(error, file=sys.stderr)
        sys.exit(1)
