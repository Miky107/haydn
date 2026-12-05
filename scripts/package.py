#!/usr/bin/env python3
"""Build one host package from the single plugin source in plugin/.

    python3 scripts/package.py HOST [--binaries DIR | --no-binaries]
        [--checksums FILE] [--output DIR] [-- CARGO_OPTIONS...]

HOST is one of: claude, codex, cursor, opencode, omp, agents, marketplace.
Every host gets the same skills, references, wrapper, and executables; only the
manifest, the location of the roles, and the way a skill names another skill
differ: `haydn:NAME` where the host namespaces plugin skills, `haydn-NAME` where
it installs them into one flat directory, and `skill://NAME` in Oh My Pi. Nothing here is copied by hand per host: the host table
below is the whole difference.

Without --binaries the script builds the executables with
scripts/build-binaries.sh (Rust). With --binaries DIR it installs
the executable from DIR instead, which is how CI and tests package
prebuilt or stub binaries. With --no-binaries the package carries no
executables: the skill wrapper downloads the release that matches its version
on first use. --checksums FILE pins that download; it is copied next to the
wrapper as SHA256SUMS.

`marketplace` writes the tree published on the `marketplace` branch: one
catalog per host family at the root and one package per host under plugins/.
Claude Code and Oh My Pi install plugins/claude, Cursor plugins/cursor, and
Codex plugins/codex. It implies --no-binaries.
"""

import argparse
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys

ROOT = Path(__file__).resolve().parent.parent
SOURCE = ROOT / "plugin"
BINARIES = ("haydn",)
ENTRY_SKILL = "haydn"
REPOSITORY = "miguelcsx/haydn"
OWNER = {"name": "Miguel Cárdenas", "url": "https://github.com/miguelcsx"}
CATEGORY = {"claude": "development", "cursor": "development", "codex": "Developer Tools"}

# output: package directory relative to --output.
# content: directory inside the package that holds skills/, agents/, libexec/.
# manifests: files from plugin/ copied to the same relative path.
# extra: files from plugin/ copied to another path in the package.
# prefix: rename every skill except the entry skill to haydn-NAME, for hosts
#         that install skills into one flat, shared directory.
# references: how a skill or role names another skill (see SKILL_REFERENCE);
#         "plugin" keeps `haydn:NAME`, "prefix" writes the renamed directory,
#         "uri" writes `skill://NAME`.
HOSTS = {
    "claude": {
        "output": "claude/haydn",
        "content": ".",
        "manifests": [".claude-plugin/plugin.json"],
        "extra": {"hooks/hooks.json": "hooks/hooks.json"},
        "asks": True,
        "reads": True,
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
        "extra": {"hooks/hooks.json": "hooks/hooks.json"},
        "catalog": ("codex", "haydn-local", "../.."),
    },
    "omp": {
        "output": "omp/haydn",
        "content": ".",
        "manifests": ["plugin.json", ".claude-plugin/plugin.json"],
        "extra": {"hosts/omp/index.ts": "index.ts", "hosts/omp/package.json": "package.json"},
        "references": "uri",
    },
    "opencode": {
        "output": "opencode/.opencode",
        "content": ".",
        "manifests": [],
        "prefix": True,
        "references": "prefix",
        "extra": {"hosts/opencode/haydn.ts": "plugins/haydn.ts"},
    },
    "agents": {
        "output": "agents/.agents",
        "content": ".",
        "manifests": [],
        "prefix": True,
        "references": "prefix",
        "role": None,
    },
}


def skill_name(name, prefix):
    return name if not prefix or name == ENTRY_SKILL else f"haydn-{name}"


# The plugin source names a skill as `haydn:NAME`, the form hosts that namespace
# plugin skills use. validate-packages.py checks that each NAME exists.
SKILL_REFERENCE = re.compile(r"\bhaydn:([a-z0-9]+(?:-[a-z0-9]+)*)")


def render_references(text, style):
    """`text` with each skill reference in the form the host resolves."""
    def name(match):
        skill = match.group(1)
        if style == "prefix":
            return skill_name(skill, True)
        if style == "uri":
            return f"skill://{skill}"
        return match.group(0)
    return SKILL_REFERENCE.sub(name, text)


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


def render_roles(host, style="plugin"):
    """Every role file a host package carries, as (path, text) pairs."""
    shared = json.loads((SOURCE / "agents/roles.hosts.json").read_text())
    layout = shared["hosts"].get(host)
    if layout is None:
        return []
    roles = []
    for role, access in sorted(shared["access"].items()):
        fields, body = split_frontmatter((SOURCE / f"agents/{role}.md").read_text())
        body = render_references(body, style)
        spec = layout[access]
        path = layout["file"].format(name=fields["name"])
        if "toml" in spec:
            if "'''" in body:
                raise ValueError(f"{role}.md cannot contain ''' for the TOML role")
            lines = [f"name = {json.dumps(fields['name'])}", f"description = {json.dumps(fields['description'])}"]
            lines += [f"{k} = {json.dumps(v)}" for k, v in spec["toml"].items()]
            lines.append(f"developer_instructions = '''\n{body}'''")
            roles.append((path, "\n".join(lines) + "\n"))
            continue
        header = {"name": fields["name"], "description": fields["description"], **spec["frontmatter"]}
        rendered = "\n".join(f"{k}:{yaml_value(v) if isinstance(v, dict) else ' ' + yaml_value(v)}" for k, v in header.items())
        roles.append((path, f"---\n{rendered}\n---\n\n{body}"))
    return roles


def copy_skill(source, destination, name, style):
    """Copy one skill, following symlinks so the package is self-contained, and
    name the skill and every skill it mentions as the host expects."""
    shutil.copytree(source, destination, symlinks=False)
    for document in destination.rglob("*.md"):
        document.write_text(render_references(document.read_text(), style))
    entry = destination / "SKILL.md"
    text = entry.read_text()
    fields, _ = split_frontmatter(text)
    if fields["name"] != name:
        entry.write_text(text.replace(f"name: {fields['name']}\n", f"name: {name}\n", 1))
    for script in ("haydn", "install.sh"):
        if (destination / "scripts" / script).exists():
            (destination / "scripts" / script).chmod(0o755)


def install_binaries(libexec, binaries, cargo_options):
    libexec.mkdir(parents=True, exist_ok=True)
    if binaries is None:
        subprocess.run(["sh", str(ROOT / "scripts/build-binaries.sh"), *cargo_options], check=True)
        sources = {"haydn": ROOT / "target/release/haydn"}
    else:
        sources = {name: Path(binaries) / name for name in BINARIES}
    for name, path in sources.items():
        if not path.is_file():
            raise FileNotFoundError(f"missing executable: {path}")
        shutil.copy2(path, libexec / name)
        (libexec / name).chmod(0o755)


def capabilities(host):
    """What this host's package delivers: the events its hook wiring reports,
    from the table in plugin/hosts/capabilities.json (ADR 0105). `haydn doctor`
    prints the same table and validate-packages.py checks it against the wiring."""
    table = json.loads((SOURCE / "hosts/capabilities.json").read_text())
    names = table["package"][host]
    names = [names] if isinstance(names, str) else names
    return {"host": host, "hosts": {name: table["hosts"][name] for name in names}}


def plugin_manifest():
    return json.loads((SOURCE / ".claude-plugin/plugin.json").read_text())


def catalog(family, name, path):
    """The marketplace catalog that lists one package at PATH for a host family."""
    manifest = plugin_manifest()
    if family == "codex":
        return {
            "name": name,
            "interface": {"displayName": "Haydn"},
            "plugins": [{
                "name": manifest["name"],
                "source": {"source": "local", "path": path},
                "policy": {"installation": "AVAILABLE", "authentication": "ON_INSTALL"},
                "category": CATEGORY[family],
            }],
        }
    return {
        "name": name,
        "description": manifest["description"],
        "owner": OWNER,
        "plugins": [{
            "name": manifest["name"],
            "description": manifest["description"],
            "version": manifest["version"],
            "category": CATEGORY[family],
            "source": path,
        }],
    }


CATALOG_FILES = {
    "claude": ".claude-plugin/marketplace.json",
    "cursor": ".cursor-plugin/marketplace.json",
    "codex": ".agents/plugins/marketplace.json",
}


def write_json(path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(data, indent=2, ensure_ascii=False) + "\n")


def marketplace(output, checksums):
    """The `marketplace` branch: catalogs at the root, packages in plugins/."""
    if output.exists():
        shutil.rmtree(output)
    output.mkdir(parents=True)
    staging = output / ".staging"
    for host in ("claude", "cursor", "codex"):
        package(host, staging, None, [], bundle=False, checksums=checksums)
        built = staging / HOSTS[host]["output"]
        shutil.move(built, output / "plugins" / host)
        write_json(output / CATALOG_FILES[host], catalog(host, "haydn", f"./plugins/{host}"))
    # Oh My Pi reads the Claude catalog; its extension and manifest ride along.
    for source, relative in HOSTS["omp"]["extra"].items():
        shutil.copy2(SOURCE / source, output / "plugins/claude" / relative)
    shutil.copy2(SOURCE / "plugin.json", output / "plugins/claude/plugin.json")
    shutil.rmtree(staging)
    shutil.copy2(SOURCE / "README.md", output / "README.md")
    return output


def package(host, output, binaries, cargo_options, bundle=True, checksums=None):
    spec = HOSTS[host]
    destination = output / spec["output"]
    top = output / spec["output"].split("/", 1)[0]
    if top.exists():
        shutil.rmtree(top)
    content = destination / spec["content"]
    content.mkdir(parents=True)
    prefix = spec.get("prefix", False)
    style = spec.get("references", "plugin")

    for skill in sorted(p for p in (SOURCE / "skills").iterdir() if (p / "SKILL.md").is_file()):
        name = skill_name(skill.name, prefix)
        copy_skill(skill, content / "skills" / name, name, style)

    for manifest in spec["manifests"]:
        target = destination / manifest
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(SOURCE / manifest, target)
    for source, relative in spec.get("extra", {}).items():
        target = (destination / relative).resolve()
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(SOURCE / source, target)
        if not spec.get("reads") and source == "hooks/hooks.json":
            # Only a host whose read tool reports finished reads announces them (ADR 0094).
            target.write_text(target.read_text().replace(" --reads\"", "\""))
        if spec.get("asks") and source == "hooks/hooks.json":
            # This host can ask the user to confirm a command; others deny it.
            text = target.read_text().replace("hook pre-tool-use\"", "hook pre-tool-use --ask\"")
            target.write_text(text)

    write_json(destination / "capabilities.json", capabilities(host))

    if spec.get("manifests"):
        shutil.copytree(SOURCE / "assets", destination / "assets", symlinks=False)
        shutil.copy2(SOURCE / "README.md", destination / "README.md")

    role_host = spec.get("role", host)
    for path, text in render_roles(role_host, style) if role_host else []:
        (content / path).parent.mkdir(parents=True, exist_ok=True)
        (content / path).write_text(text)

    catalog_spec = spec.get("catalog")
    if catalog_spec:
        family, name, up = catalog_spec
        write_json((destination / up / CATALOG_FILES[family]).resolve(),
                   catalog(family, name, f"./{Path(spec['output']).relative_to(Path(spec['output']).parts[0])}"))

    if checksums:
        for wrapper in (content / "skills").glob("*/scripts/install.sh"):
            shutil.copy2(checksums, wrapper.with_name("SHA256SUMS"))
    if bundle:
        install_binaries(content / "libexec", binaries, cargo_options)
    return top


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("host", choices=sorted([*HOSTS, "marketplace"]))
    source = parser.add_mutually_exclusive_group()
    source.add_argument("--binaries", help="install prebuilt executables from this directory")
    source.add_argument("--no-binaries", action="store_true",
                        help="ship no executables; the wrapper downloads the release")
    parser.add_argument("--checksums", help="SHA256SUMS that pins the release download")
    parser.add_argument("--output", default=str(ROOT / "dist"), help="output root (default: dist/)")
    parser.add_argument("cargo_options", nargs="*", help="options after -- are passed to cargo build")
    args = parser.parse_args()
    if args.host == "marketplace":
        top = marketplace(Path(args.output), args.checksums)
    else:
        top = package(args.host, Path(args.output), args.binaries, args.cargo_options,
                      bundle=not args.no_binaries, checksums=args.checksums)
    print(top)


if __name__ == "__main__":
    sys.exit(main())
