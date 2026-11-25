#!/usr/bin/env python3
"""Build one host package from the single plugin source in plugin/.

    python3 scripts/package.py HOST [--binaries DIR] [--output DIR] [-- CARGO_OPTIONS...]

HOST is one of: claude, codex, cursor, opencode, omp, agents. Every host gets
the same skills, references, wrapper, and executables; only the manifest, the
location of the reviewer role, and (for flat skill directories) the skill names
differ. Nothing here is copied by hand per host: the host table below is the
whole difference.

Without --binaries the script builds the executables with
scripts/build-binaries.sh (Rust and Go 1.27.4). With --binaries DIR it installs
the four executables from DIR instead, which is how CI and tests package
prebuilt or stub binaries.
"""

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys

ROOT = Path(__file__).resolve().parent.parent
SOURCE = ROOT / "plugin"
BINARIES = ("haydn", "haydn-structural", "haydn-complexity", "haydn-go-complexity")
ENTRY_SKILL = "haydn"

# output: package directory relative to --output.
# content: directory inside the package that holds skills/, agents/, libexec/.
# manifests: files from plugin/ copied to the same relative path.
# extra: files from plugin/ copied to another path in the package.
# prefix: rename every skill except the entry skill to haydn-NAME, for hosts
#         that install skills into one flat, shared directory.
HOSTS = {
    "claude": {
        "output": "claude/haydn",
        "content": ".",
        "manifests": [".claude-plugin/plugin.json"],
    },
    "cursor": {
        "output": "cursor/haydn",
        "content": ".",
        "manifests": [".cursor-plugin/plugin.json"],
    },
    "codex": {
        "output": "codex/plugins/haydn",
        "content": ".",
        "manifests": [".codex-plugin/plugin.json"],
        "extra": {"hosts/codex/marketplace.json": "../../.agents/plugins/marketplace.json"},
    },
    "omp": {
        "output": "omp/haydn",
        "content": ".",
        "manifests": ["plugin.json", ".claude-plugin/plugin.json"],
        "extra": {"hosts/omp/index.ts": "index.ts", "hosts/omp/package.json": "package.json"},
    },
    "opencode": {
        "output": "opencode/.opencode",
        "content": ".",
        "manifests": [],
        "prefix": True,
    },
    "agents": {
        "output": "agents/.agents",
        "content": ".",
        "manifests": [],
        "prefix": True,
        "role": None,
    },
}


def skill_name(name, prefix):
    return name if not prefix or name == ENTRY_SKILL else f"haydn-{name}"


def split_frontmatter(text):
    _, header, body = text.split("---", 2)
    fields = {}
    for line in header.strip().splitlines():
        key, value = line.split(":", 1)
        fields[key.strip()] = value.strip()
    return fields, body.strip() + "\n"


def yaml_value(value, indent=0):
    if isinstance(value, dict):
        pad = "  " * (indent + 1)
        return "\n" + "\n".join(f"{pad}{k}:{yaml_value(v, indent + 1) if isinstance(v, dict) else ' ' + yaml_value(v)}" for k, v in value.items())
    if isinstance(value, str) and value and not any(c in value for c in ":#`'\"{}[]") and value.strip() == value:
        return value
    return json.dumps(value)


def render_role(host):
    hosts = json.loads((SOURCE / "agents/reviewer.hosts.json").read_text())
    spec = hosts.get(host)
    if spec is None:
        return None
    fields, body = split_frontmatter((SOURCE / "agents/reviewer.md").read_text())
    if "toml" in spec:
        if "'''" in body:
            raise ValueError("reviewer.md cannot contain ''' for the TOML role")
        lines = [f"name = {json.dumps(fields['name'])}", f"description = {json.dumps(fields['description'])}"]
        lines += [f"{k} = {json.dumps(v)}" for k, v in spec["toml"].items()]
        lines.append(f"developer_instructions = '''\n{body}'''")
        return spec["file"], "\n".join(lines) + "\n"
    header = {"name": fields["name"], "description": fields["description"], **spec.get("frontmatter", {})}
    rendered = "\n".join(f"{k}:{yaml_value(v) if isinstance(v, dict) else ' ' + yaml_value(v)}" for k, v in header.items())
    return spec["file"], f"---\n{rendered}\n---\n\n{body}"


def copy_skill(source, destination, name):
    """Copy one skill, following symlinks so the package is self-contained."""
    shutil.copytree(source, destination, symlinks=False)
    entry = destination / "SKILL.md"
    text = entry.read_text()
    fields, _ = split_frontmatter(text)
    if fields["name"] != name:
        text = text.replace(f"name: {fields['name']}\n", f"name: {name}\n", 1)
        entry.write_text(text)
    (destination / "scripts/haydn").chmod(0o755)


def install_binaries(libexec, binaries, cargo_options):
    libexec.mkdir(parents=True, exist_ok=True)
    if binaries is None:
        subprocess.run(["sh", str(ROOT / "scripts/build-binaries.sh"), *cargo_options], check=True)
        target = ROOT / "target"
        sources = {
            "haydn": target / "release/haydn",
            "haydn-structural": target / "release/haydn-structural",
            "haydn-complexity": target / "complexity/release/haydn-complexity",
            "haydn-go-complexity": target / "go-complexity/haydn-go-complexity",
        }
    else:
        sources = {name: Path(binaries) / name for name in BINARIES}
    for name, path in sources.items():
        if not path.is_file():
            raise FileNotFoundError(f"missing executable: {path}")
        shutil.copy2(path, libexec / name)
        (libexec / name).chmod(0o755)
    licenses = libexec.parent / "third-party-licenses"
    licenses.mkdir(exist_ok=True)
    for provider in ("go-complexity", "structural"):
        for path in sorted((ROOT / "providers" / provider / "licenses").glob("*.txt")):
            shutil.copy2(path, licenses / path.name)
    notice = ROOT / "providers/complexity/NOTICE"
    if notice.is_file():
        shutil.copy2(notice, libexec.parent / "THIRD_PARTY_NOTICES")


def package(host, output, binaries, cargo_options):
    spec = HOSTS[host]
    destination = output / spec["output"]
    top = output / spec["output"].split("/", 1)[0]
    if top.exists():
        shutil.rmtree(top)
    content = destination / spec["content"]
    content.mkdir(parents=True)
    prefix = spec.get("prefix", False)

    for skill in sorted(p for p in (SOURCE / "skills").iterdir() if (p / "SKILL.md").is_file()):
        name = skill_name(skill.name, prefix)
        copy_skill(skill, content / "skills" / name, name)

    for manifest in spec["manifests"]:
        target = destination / manifest
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(SOURCE / manifest, target)
    for source, relative in spec.get("extra", {}).items():
        target = (destination / relative).resolve()
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(SOURCE / source, target)

    if spec.get("manifests"):
        shutil.copytree(SOURCE / "assets", destination / "assets", symlinks=False)
        shutil.copy2(SOURCE / "README.md", destination / "README.md")

    role = render_role(spec.get("role", host)) if spec.get("role", host) else None
    if role:
        path, text = role
        (content / path).parent.mkdir(parents=True, exist_ok=True)
        (content / path).write_text(text)

    install_binaries(content / "libexec", binaries, cargo_options)
    return top


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("host", choices=sorted(HOSTS))
    parser.add_argument("--binaries", help="install prebuilt executables from this directory")
    parser.add_argument("--output", default=str(ROOT / "dist"), help="output root (default: dist/)")
    parser.add_argument("cargo_options", nargs="*", help="options after -- are passed to cargo build")
    args = parser.parse_args()
    top = package(args.host, Path(args.output), args.binaries, args.cargo_options)
    print(top)


if __name__ == "__main__":
    sys.exit(main())
