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
BINARIES = ("haydn",)
PACKAGES = {
    "claude": "claude/haydn",
    "cursor": "cursor/haydn",
    "codex": "codex/plugins/haydn",
    "omp": "omp/haydn",
    "opencode": "opencode/.opencode",
    "agents": "agents/.agents",
}
# The file in each package that wires `haydn hook` into the host.
HOOK_FILES = {"claude": "hooks/hooks.json", "codex": "hooks/hooks.json", "omp": "index.ts",
              "opencode": "plugins/haydn.ts"}
MANIFESTS = ("plugin.json", ".claude-plugin/plugin.json", ".codex-plugin/plugin.json",
             ".cursor-plugin/plugin.json", "hosts/omp/package.json")
# Words that name a coding agent, a model vendor, or AI tooling. ADR 0051 keeps
# them out of the core; the plugin is the only place that knows about hosts.
# "Cursor" is matched only capitalized: a lowercase `cursor` is an ordinary
# word in code, not the editor.
CORE_DENY = re.compile(
    r"(?i:\b(claude|anthropic|codex|openai|opencode|gemini|copilot|"
    r"llm|subagent|native[_-]role|AGENTS\.md|CLAUDE\.md)\b)|\bCursor\b")
# The hexagonal dependency rule (ADR 0052): only adapters and the composition
# roots (the binaries) may name adapters or touch the filesystem, processes,
# the database, the environment, or a clock. The core crates reach all of
# them through ports in coordinator/ports.rs and repository.rs, so no file in
# them is exempt.
CORE_CRATES = ("haydn-core",)
INFRASTRUCTURE = re.compile(
    r"\badapters::|\bstd::(process|fs|env|net)\b|\bCommand::new\b|\brusqlite\b|"
    r"\btempfile\b|\bSystemTime\b|\bInstant::now\b|\bthread::sleep\b")
# The same rule at crate level: the core crates may depend only inward, never
# on an adapter, the CLI, or a crate that reaches the database, temporary
# files, or randomness. Adapters may not depend on the CLI.
CORE_ALLOWED_HAYDN = {"haydn-core": set()}
CORE_DENIED_CRATES = {"rusqlite", "tempfile", "sha1", "clap"}
CORE_DENIED_FEATURES = {"uuid": {"v4", "fast-rng"}}
ROLE_FIELDS = {"name", "description"}
# plugin/skills.toml lists every skill and its type (ADR 0067). Principles and
# the worker skill are for the model only; no skill may refuse the model,
# because a host's Skill tool cannot then load it.
MANIFEST = SOURCE / "skills.toml"
SKILL_TYPES = {"router", "playbook", "technique", "internal"}
HIDDEN_TYPES = {"internal"}
SKILL_REFERENCE = re.compile(r"\bhaydn:([a-z0-9]+(?:-[a-z0-9]+)*)")
# How each host package names a skill (scripts/package.py renders it).
REFERENCE_STYLE = {"claude": "plugin", "cursor": "plugin", "codex": "plugin", "omp": "uri",
                   "opencode": "prefix", "agents": "prefix"}
ENTRY_SKILL = "haydn"
# The tree a skill's size is compared with; no Git or no such ref skips the delta.
BASELINE_REF = "origin/main"
REFERENCE_LINK = re.compile(r"\]\((references/[^\s)]*)\)")
REFERENCE_FILE = re.compile(r"references/[A-Za-z0-9_-]+\.md")
# What a host should load at once, with a method skill's playbooks included.
PACKAGED_LINES = 500
# Warnings (ADR 0102): size and trigger hygiene that never fails the build,
# like the size table. They print at the end and are collected in WARNINGS.
WARNINGS = []
# What a host keeps of one skill when it compacts the conversation, in tokens.
# Claude Code re-attaches the first 5,000 tokens of the most recent invocation
# of each skill (https://code.claude.com/docs/en/skills, "Skill content
# lifecycle"). A host absent here has no documented value and is not checked.
COMPACTION_TOKENS = {"claude": 5000}
# Tokens are estimated from characters; four per token is the usual rule of thumb.
CHARACTERS_PER_TOKEN = 4
# Tool names that belong to some host and to no other: a skill packaged for a
# host should not name another's. Each table cites its source; a host with no
# source we can cite is not linted, and the validator says so once.
HOST_TOOLS = {
    # https://code.claude.com/docs/en/tools-reference lists each of these.
    "claude": {"AskUserQuestion", "TodoWrite", "NotebookEdit", "WebFetch", "WebSearch", "ExitPlanMode"},
    # OpenAI's Codex prompting guide names apply_patch and update_plan:
    # https://developers.openai.com/cookbook/examples/gpt-5/codex_prompting_guide
    "codex": {"apply_patch", "update_plan"},
}
# Hosts packaged here with no cited source for their tool names: plugin/hosts/omp
# and plugin/hosts/opencode only map edit, write, bash and patch (none is a
# distinctive name), and cursor and the generic agents package document none.
UNLINTED_HOSTS = ("cursor", "omp", "opencode", "agents")
# Two skill descriptions whose normalized word sets overlap more than this
# (Jaccard) compete for the same triggers. The set today peaks at 0.29
# (the highest pair among the skills); 0.35 leaves room above that.
OVERLAP_THRESHOLD = 0.35
STOP_WORDS = frozenset(
    "a an the and or of to in on for with from by at as is are be it its this that these those use when asks "
    "ask any not no into than then so if but about over via per each such can may will do does done only also "
    "their them they you your we our my me i which who what how why where there here has have had was were been "
    "being up out off s".split())
NAME = re.compile(r"^[a-z0-9]+(?:-[a-z0-9]+)*$")
FLAG = re.compile(r"(?<![\w-])--([a-z][a-z0-9-]*)")
WORD = re.compile(r"[a-z][a-z-]*")
# Frontmatter keys each host reads from a read role, and the check that keeps
# it read-only there (ADR 0051).
ROLE_KEYS = {"claude": {"tools"}, "cursor": {"readonly"}, "opencode": {"mode", "permission"},
             "omp": {"tools", "spawns"}, "codex": {"sandbox_mode"}}
ROLE_READ_ONLY = {
    "claude": lambda f: not {"Edit", "Write", "Bash", "NotebookEdit"} & {t.strip() for t in f["tools"].split(",")},
    "cursor": lambda f: f["readonly"] is True,
    "opencode": lambda f: all(f["permission"].get(k) == "deny" for k in ("edit", "bash", "webfetch")),
    "omp": lambda f: not {"edit", "write", "bash"} & set(f["tools"]),
    "codex": lambda f: f["sandbox_mode"] == "read-only",
}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def frontmatter(path):
    return frontmatter_text(path.read_text(), path, skill=path.name == "SKILL.md")


def frontmatter_text(text, path="SKILL.md", *, skill=False):
    require(text.startswith("---\n"), f"{path}: missing frontmatter")
    header, body = text[4:].split("\n---\n", 1)
    fields = {}
    for line in header.splitlines():
        if skill:
            match = re.fullmatch(r"([a-z][a-z-]*): (.+)", line)
            require(match and match[1] not in fields, f"{path}: malformed or duplicate skill field: {line}")
            key, value = match.groups()
        elif line and not line.startswith((" ", "\t")):
            key, value = (part.strip() for part in line.split(":", 1))
        else:
            continue
        fields[key] = value
    # Skill metadata uses a portable subset of YAML. JSON strings preserve colons,
    # quotes and comments literally when the native host parses the header.
    if skill:
        raw = fields.get("description", "")
        try:
            description = json.loads(raw)
        except ValueError:
            description = None
        require(isinstance(description, str) and description,
                f"{path}: description must be a JSON-quoted string")
        require(NAME.fullmatch(fields.get("name", "")), f"{path}: expected a plain skill name")
        require(fields.get("user-invocable", "false") == "false",
                f"{path}: user-invocable must be false when present")
        fields["description"] = description
    return fields, body.strip()


def cli_tree(binary, path=()):
    """The command tree the executable accepts, read from its own help: each
    node's options and subcommands, recursively."""
    text = subprocess.run([binary, *path, "--help"], capture_output=True, text=True).stdout
    flags, children, section = set(), {}, None
    for line in text.splitlines():
        if line and not line.startswith(" "):
            section = line.split(":", 1)[0].strip().lower()
            continue
        if section == "commands":
            match = re.match(r"\s{2,}([a-z][a-z-]*)(\s|$)", line)
            if match and match.group(1) != "help":
                children[match.group(1)] = None
        elif section == "options":
            match = re.match(r"\s+(?:-\w, )?--([a-z][a-z0-9-]*)", line)
            if match:
                flags.add(match.group(1))
    for name in children:
        children[name] = cli_tree(binary, (*path, name))
    return {"flags": flags, "commands": children}


def descendant_flags(node):
    flags = set(node["flags"])
    for child in node["commands"].values():
        flags |= descendant_flags(child)
    return flags


def cited_commands(text):
    """Command lines a document cites: fenced lines that start with the
    wrapper or `haydn`, and inline code spans. Returns (prefixed, words)."""
    cited, prose = [], []
    fenced = False
    lines = text.splitlines()
    index = 0
    while index < len(lines):
        line = lines[index]
        if line.lstrip().startswith("```"):
            fenced = not fenced
        elif fenced:
            if re.match(r"\s*(scripts/)?haydn ", line):
                while line.endswith("\\") and index + 1 < len(lines):
                    index += 1
                    line = line[:-1] + " " + lines[index]
                cited.append(line.strip())
        else:
            prose.append(line)
        index += 1
    for span in re.findall(r"`([^`]+)`", "\n".join(prose)):
        cited.append(" ".join(span.split()))
    result = []
    for line in cited:
        prefixed = re.match(r"(?:scripts/)?haydn(?: |$)", line)
        words = line[prefixed.end():].split() if prefixed else line.split()
        if words:
            result.append((bool(prefixed), words))
    return result


def check_commands(path, text, tree):
    """Every cited command, subcommand and flag must exist in the CLI."""
    for prefixed, words in cited_commands(text):
        name = words[0]
        if not WORD.fullmatch(name):
            continue
        if name not in tree["commands"]:
            require(not prefixed, f"{path}: unknown command `haydn {name}`")
            continue
        chain, node = [name], tree["commands"][name]
        allowed = set(node["flags"])
        if node["commands"] and len(words) > 1 and WORD.fullmatch(words[1]):
            require(words[1] in node["commands"], f"{path}: unknown command `haydn {name} {words[1]}`")
            chain.append(words[1])
            node = node["commands"][words[1]]
        allowed |= descendant_flags(node)
        for flag in FLAG.findall(" ".join(words[1:])):
            require(flag in allowed, f"{path}: `haydn {' '.join(chain)}` has no --{flag}")


def render_references(text, style):
    """`text` with each `haydn:NAME` in the form a host package uses."""
    def name(match):
        skill = match.group(1)
        if style == "prefix":
            return skill if skill == ENTRY_SKILL else f"haydn-{skill}"
        return f"skill://{skill}" if style == "uri" else match.group(0)
    return SKILL_REFERENCE.sub(name, text)


def skill_manifest():
    data = tomllib.loads(MANIFEST.read_text())
    skills = data["skills"]
    for name, entry in skills.items():
        require(entry.get("type") in SKILL_TYPES, f"skills.toml: {name} has no type among {sorted(SKILL_TYPES)}")
        require(set(entry) <= {"type", "router"}, f"skills.toml: {name} has unknown keys {sorted(entry)}")
        if entry["type"] == "playbook":
            require(skills.get(entry.get("router"), {}).get("type") == "router",
                    f"skills.toml: playbook {name} must name its router")
    return data["budget"], skills, frozenset(data.get("references", {}).get("nested", ()))


def baseline(path):
    """`path` as `origin/main` has it: its text, "" when main lacks it, or
    None when there is no Git or no such ref (the size table then skips its
    delta)."""
    def git(*args):
        try:
            return subprocess.run(["git", *args], cwd=ROOT, capture_output=True, text=True)
        except OSError:
            return None
    if not (probe := git("rev-parse", "--verify", "--quiet", f"{BASELINE_REF}^{{commit}}")) or probe.returncode:
        return None
    shown = git("show", f"{BASELINE_REF}:{path}")
    return shown.stdout if shown and shown.returncode == 0 else ""


def size_table(rows):
    """The words, description characters and growth against main of each
    skill, as lines to print. A warning, never a failure."""
    compared = any(row["words_before"] is not None for row in rows)
    head = ["skill", "type", "words", "desc"] + (["Δwords", "Δdesc", ""] if compared else [])
    lines = [head]
    for row in rows:
        line = [row["name"], row["type"], str(row["words"]), str(row["desc"])]
        if compared:
            before = row["words_before"]
            if before is None:
                line += ["", "", ""]
            else:
                grew = row["words"] - before
                line += [f"{grew:+d}", f"{row['desc'] - row['desc_before']:+d}",
                         f"grew +{grew}" if grew > 0 else ""]
        lines.append(line)
    total = ["total", "", str(sum(r["words"] for r in rows)), str(sum(r["desc"] for r in rows))]
    if compared:
        words = sum(r["words"] - r["words_before"] for r in rows if r["words_before"] is not None)
        desc = sum(r["desc"] - r["desc_before"] for r in rows if r["words_before"] is not None)
        grown = sum(1 for r in rows if r["words_before"] is not None and r["words"] > r["words_before"])
        total += [f"{words:+d}", f"{desc:+d}", f"{grown} grew" if grown else ""]
    lines.append(total)
    widths = [max(len(line[i]) for line in lines) for i in range(len(head))]
    out = [" ".join(cell.ljust(w) if i < 2 else cell.rjust(w) for i, (cell, w) in enumerate(zip(line, widths))).rstrip()
           for line in lines]
    if not compared:
        out.append(f"(no delta: {BASELINE_REF} is not available here)")
    return out


def check_references(name, kind, body, allowed=frozenset()):
    """A leaf links `references/NAME.md` one level deep: each such link
    resolves, and a reference links to no further reference. A router is the
    index of its references and is not held to the second rule. A reference
    named in `allowed` (skills.toml `[references] nested`) is a known debt;
    returns the names of those that still nest."""
    nested = set()
    skill = SOURCE / f"skills/{name}"
    for target in REFERENCE_LINK.findall(body):
        stem = target.split("#")[0]
        require(REFERENCE_FILE.fullmatch(stem) and (skill / stem).is_file(),
                f"{skill}/SKILL.md: `{target}` must be references/NAME.md and exist")
    if kind == "router":
        return nested
    for reference in sorted(skill.glob("references/*")):
        if not reference.is_file():
            continue
        text = reference.read_text()
        for target in re.findall(r"\]\(([^\s)#]+)", text):
            if "://" in target:
                continue
            resolved = os.path.normpath(os.path.join(reference.parent, target))
            sibling = os.path.dirname(resolved) == os.path.normpath(reference.parent) or "references" in Path(target).parts
            if sibling and os.path.basename(resolved) != reference.name:
                require(reference.name in allowed,
                        f"{reference}: links `{target}`; a reference links to no further reference")
                nested.add(reference.name)
    return nested


def check_skills(budget, skills, allowed=frozenset()):
    """The skill set against the manifest: frontmatter flags, the listing
    budget, that references stay one level deep, and that every skill a
    document names exists and every leaf is reachable from a router. Body
    and description sizes are returned for the size table, never enforced."""
    shipped = sorted(path.name for path in (SOURCE / "skills").iterdir() if path.is_dir())
    require(shipped == sorted(skills),
            f"plugin/skills and skills.toml differ: {sorted(set(shipped) ^ set(skills))}")
    listing, bodies, rows, nested = 0, {}, [], set()
    for name, entry in skills.items():
        kind = entry["type"]
        path = SOURCE / f"skills/{name}/SKILL.md"
        fields, body = frontmatter(path)
        require("disable-model-invocation" not in fields,
                f"{path}: disable-model-invocation keeps the Skill tool from loading it")
        hidden = kind in HIDDEN_TYPES
        expected = {"name", "description"} | ({"user-invocable"} if hidden else set())
        require(set(fields) == expected, f"{path}: frontmatter must be exactly {sorted(expected)}")
        if hidden:
            require(fields["user-invocable"] == "false", f"{path}: a {kind} skill is `user-invocable: false`")
        nested |= check_references(name, kind, body, allowed)
        before = baseline(f"plugin/skills/{name}/SKILL.md")
        old = frontmatter_text(before) if before else None
        if old and old[0]["description"].startswith('"'):
            old[0]["description"] = json.loads(old[0]["description"])
        rows.append({"name": name, "type": kind, "words": len(body.split()), "desc": len(fields["description"]),
                     "words_before": None if before is None else len(old[1].split()) if old else 0,
                     "desc_before": None if before is None else len(old[0]["description"]) if old else 0})
        listing += len(fields["name"]) + len(fields["description"])
        bodies[name] = body
    require(listing <= budget["listing"],
            f"the skill listing has {listing} characters of names and descriptions; the host truncates past {budget['listing']}")

    documents = [SOURCE / "AGENTS.md", *sorted((SOURCE / "agents").glob("*.md")),
                 *sorted((SOURCE / "references").glob("*.md")), *sorted((SOURCE / "skills").glob("*/SKILL.md"))]
    for document in documents:
        for named in SKILL_REFERENCE.findall(document.read_text()):
            require(named in skills, f"{document}: names `haydn:{named}`, which is not a skill")

    require(allowed <= nested, f"skills.toml [references] nested lists {sorted(allowed - nested)}, "
            "which no longer link another reference; remove them")

    routed = set()
    for name, entry in skills.items():
        if entry["type"] == "router":
            routed |= set(SKILL_REFERENCE.findall(bodies[name]))
        if entry["type"] == "playbook":
            require(name in SKILL_REFERENCE.findall(bodies[entry["router"]]),
                    f"router {entry['router']} does not route to its playbook {name}")
    for name, entry in skills.items():
        if entry["type"] == "technique":
            require(name in routed, f"no router names `haydn:{name}`")
    for stem in sorted(p.stem for p in (SOURCE / "agents").glob("*.md")):
        first = frontmatter(SOURCE / f"agents/{stem}.md")[1].splitlines()[0]
        require("`haydn:worker`" in first, f"agents/{stem}.md must first load the `haydn:worker` skill")
    return listing, rows


def warn(message):
    WARNINGS.append(message)


def compaction_warning(host, name, text):
    """A warning when a packaged SKILL.md is larger than what `host` keeps of
    a skill at compaction, or None. Hosts without a documented value pass."""
    limit = COMPACTION_TOKENS.get(host)
    tokens = len(text) // CHARACTERS_PER_TOKEN
    if limit is None or tokens <= limit:
        return None
    return (f"{host}: {name}/SKILL.md is about {tokens} tokens; {host} keeps the first {limit} of a skill "
            "when it compacts, so the rest is lost mid-session")


def foreign_tools(host, text):
    """The tool names `text` uses that another host has and `host` lacks."""
    if host not in HOST_TOOLS:
        return []
    known = set().union(*HOST_TOOLS.values())
    named = {token for token in re.findall(r"[A-Za-z_]+", text) if token in known}
    return sorted(named - HOST_TOOLS[host])


def description_words(description):
    return {word for word in re.findall(r"[a-z0-9]+", description.lower())
            if word not in STOP_WORDS and len(word) > 1}


def description_overlaps(descriptions, threshold=OVERLAP_THRESHOLD, routers=frozenset()):
    """Pairs of skills, with their Jaccard overlap, whose descriptions share
    more than `threshold` of their normalized words; the strongest first.
    Two routers are not paired: they share one clause by design, saying each
    is the entry point when no more specific skill matches."""
    words = {name: description_words(text) for name, text in descriptions.items()}
    pairs = []
    names = sorted(words)
    for index, left in enumerate(names):
        for right in names[index + 1:]:
            if left in routers and right in routers:
                continue
            union = words[left] | words[right]
            score = len(words[left] & words[right]) / len(union) if union else 0.0
            if score > threshold:
                pairs.append((score, left, right))
    return sorted(pairs, reverse=True)


def role_bodies():
    """Each shared role's name and body, checking its frontmatter."""
    shared = json.loads((SOURCE / "agents/roles.hosts.json").read_text())
    files = sorted(p.stem for p in (SOURCE / "agents").glob("*.md"))
    require(files == sorted(shared["access"]), "roles.hosts.json must give every role file an access, and no other")
    roles = {}
    for stem in files:
        fields, body = frontmatter(SOURCE / f"agents/{stem}.md")
        require(set(fields) == ROLE_FIELDS, f"{stem}.md frontmatter must be exactly name and description")
        require(fields["name"] == f"haydn-{stem}", f"{stem}.md must be named haydn-{stem}")
        roles[fields["name"]] = body
    return roles


def check_role_hosts():
    shared = json.loads((SOURCE / "agents/roles.hosts.json").read_text())
    require(shared["access"].get("reviewer") == "read", "the reviewer must be read-only")
    require(shared["access"].get("evaluator") == "read", "the evaluator must be read-only")
    hosts = shared["hosts"]
    require(set(hosts) == set(ROLE_KEYS), f"roles.hosts.json must cover exactly {sorted(ROLE_KEYS)}")
    for host, layout in hosts.items():
        fields = layout["read"].get("toml", layout["read"].get("frontmatter", {}))
        require(set(fields) == ROLE_KEYS[host], f"roles.hosts.json: {host} keys must be {sorted(ROLE_KEYS[host])}")
        require(ROLE_READ_ONLY[host](fields), f"roles.hosts.json: {host} read roles are not read-only")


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

    tree = cli_tree(binary) if binary else None
    budget, skills, nested = skill_manifest()
    for skill in sorted((SOURCE / "skills").iterdir()):
        entry = skill / "SKILL.md"
        require(entry.is_file(), f"{skill}: missing SKILL.md")
        fields, body = frontmatter(entry)
        require(fields["name"] == skill.name and NAME.match(skill.name), f"{entry}: name must match its directory")
        require(len(fields["description"]) <= 1024, f"{entry}: description is too long")
        require(len(body.splitlines()) <= 500, f"{entry}: body exceeds 500 lines")
        # A skill that calls the tool carries the shared wrapper beside it.
        if "scripts/haydn" in body or (skill / "scripts").exists():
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
            if tree:
                check_commands(path, text, tree)

    if tree:
        require("hook" in tree["commands"], "the executable lacks `haydn hook`, which the hook wiring runs")

    # A subagent's shell does not set the host's variable for the plugin directory, and
    # its role file and the plugin's own references are the text it reads.
    for path in [*(SOURCE / "agents").glob("*.md"), *(SOURCE / "references").glob("*.md"), SOURCE / "AGENTS.md"]:
        require("CLAUDE_PLUGIN_ROOT" not in path.read_text(),
                f"{path}: a subagent's shell does not set CLAUDE_PLUGIN_ROOT; use scripts/haydn as the skills do")

    fallback = (SOURCE / "AGENTS.md").read_text()
    if tree:
        check_commands(SOURCE / "AGENTS.md", fallback, tree)
    require("`haydn version --json`" in fallback, "plugin/AGENTS.md must point at `haydn version --json`")

    roles = role_bodies()
    listing, rows = check_skills(budget, skills, nested)
    for stem in role_bodies():
        stem = stem.removeprefix("haydn-")
        name = "reviewer.md" if stem == "reviewer" else f"role-{stem}.md"
        carried = [path for path in SOURCE.glob(f"skills/*/references/{name}")]
        require(carried and all(path.resolve() == (SOURCE / f"agents/{stem}.md").resolve() for path in carried),
                f"a skill must carry the shared {stem} role as references/{name}")
    check_role_hosts()
    return version, roles, listing, rows


def check_packages(dist, version, roles):
    identities, found = {}, []
    for host, relative in PACKAGES.items():
        package = dist / relative
        if not package.is_dir():
            continue
        found.append(host)
        check_package(host, package, version, roles, identities)
    return found


def check_package(host, package, version, roles, identities):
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
    check_package_references(host, package, {skill.name for skill in skills})
    for skill in skills:
        fields, _ = frontmatter(skill / "SKILL.md")
        require(fields["name"] == skill.name, f"{host}: {skill.name} name differs from its directory")
        body = (skill / "SKILL.md").read_text()
        lines = len(body.splitlines())
        require(lines <= PACKAGED_LINES, f"{host}: {skill.name}/SKILL.md has {lines} lines; keep it under {PACKAGED_LINES}")
        if message := compaction_warning(host, skill.name, body):
            warn(message)
        for tool in foreign_tools(host, body):
            warn(f"{host}: {skill.name}/SKILL.md names the tool {tool}, which {host} does not have")
        if not (skill / "scripts").exists():
            require("scripts/haydn" not in body, f"{host}: {skill.name} calls scripts/haydn but lacks it")
            continue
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
    style = REFERENCE_STYLE[host]
    carried = list((package / "skills").glob("*/references/reviewer.md"))
    require(carried and all(frontmatter(path)[1] == render_references(roles["haydn-reviewer"], style)
                            for path in carried), f"{host}: no skill carries the shared reviewer role")
    if host in HOOK_FILES:
        check_hooks(host, package, package / HOOK_FILES[host])
    check_capabilities(host, package)
    if host == "agents":
        return
    for name, body in roles.items():
        found = list(package.rglob(f"agents/{name}.md")) + list(package.rglob(f"{name}.toml"))
        require(found, f"{host}: missing the {name} role")
        for path in found:
            text = (tomllib.loads(path.read_text())["developer_instructions"] if path.suffix == ".toml"
                    else frontmatter(path)[1])
            require(text.strip() == render_references(body, style).strip(),
                    f"{host}: {name} differs from the shared role")


def check_package_references(host, package, installed):
    """Every skill a packaged skill or role names, in the host's form, is one
    the package installs."""
    style = REFERENCE_STYLE[host]
    documents = [*package.glob("skills/**/*.md"), *package.rglob("agents/*.md"), *package.rglob("agents/*.toml")]
    for document in documents:
        text = document.read_text()
        named = set(SKILL_REFERENCE.findall(text))
        if style == "uri":
            require(not named, f"{host}: {document} names a skill as haydn:NAME, not skill://NAME")
            named = set(re.findall(r"skill://([a-z0-9-]+)", text))
        elif style == "prefix":
            require(not named, f"{host}: {document} names a skill as haydn:NAME, not by its directory")
            named = {match for match in re.findall(r"`(haydn-[a-z0-9-]+)`", text)
                     if not match.startswith(("haydn-investigator", "haydn-designer", "haydn-implementer",
                                              "haydn-integrator", "haydn-adversary", "haydn-evaluator", "haydn-reviewer"))}
        missing = sorted(name for name in named if name not in installed)
        require(not missing, f"{host}: {document.relative_to(package)} names skills the package lacks: {missing}")


def check_hooks(host, package, path):
    """The hook wiring runs the entry skill's wrapper for the stop and tool
    hook events, and for session start where the host has it."""
    require(path.is_file(), f"{host}: missing {path.relative_to(package)}")
    text = path.read_text()
    if path.suffix == ".json":
        commands = [hook["command"] for groups in json.loads(text)["hooks"].values()
                    for group in groups for hook in group["hooks"]]
        wrappers = {str(Path(command.split('"')[1].replace("${CLAUDE_PLUGIN_ROOT}", str(package))).resolve())
                    for command in commands}
        # The event follows `hook`; flags after it, such as --ask, are not events.
        events = {command.split(" hook ", 1)[1].split()[0] for command in commands}
    else:
        wrappers = {str((path.parent / target).resolve())
                    for target in re.findall(r'new URL\("([^"]+)", import\.meta\.url\)', text)}
        events = set(re.findall(r'decide\("([a-z-]+)"', text))
    require({"stop", "pre-tool-use"} <= events
            <= {"stop", "pre-tool-use", "post-tool-use", "user-prompt-submit", "session-start"},
            f"{host}: hooks cover {sorted(events)}")
    require(wrappers == {str((package / "skills/haydn/scripts/haydn").resolve())},
            f"{host}: hooks must run skills/haydn/scripts/haydn, not {sorted(wrappers)}")


# What each hook event of a JSON hook file reports, in the vocabulary of
# plugin/hosts/capabilities.json.
JSON_EVENTS = {"SessionStart": "session-start", "UserPromptSubmit": "prompt", "PreToolUse": "pre-tool",
               "PostToolUse": "post-tool", "Stop": "stop", "SubagentStop": "delegate-stop"}


def check_capabilities(host, package):
    """The package records what its host delivers (ADR 0105), and a host whose
    format supports hooks declares the hooks it ships: a hooks file that its
    host's manifest never names runs nowhere, as Codex's did in 0.7.0."""
    table = load(SOURCE / "hosts/capabilities.json")
    recorded = load(package / "capabilities.json")
    names = table["package"][host]
    names = [names] if isinstance(names, str) else names
    require(recorded == {"host": host, "hosts": {name: table["hosts"][name] for name in names}},
            f"{host}: capabilities.json differs from plugin/hosts/capabilities.json")
    for name in names:
        row = table["hosts"][name]
        unknown = set(row["events"]) - set(table["events"])
        require(not unknown, f"{name}: capability table names unknown events {sorted(unknown)}")
        hooks = row["hooks"]
        if hooks is None:
            require(not row["events"], f"{name}: delivers {row['events']} but ships no hooks")
            continue
        file = package / hooks["file"]
        require(file.is_file(), f"{host}: {name} delivers {row['events']} but the package lacks {hooks['file']}")
        declared = hooks["declared_in"]
        if declared:
            value = load(package / declared["manifest"])
            for key in declared["key"]:
                require(isinstance(value, dict) and key in value,
                        f"{host}: {declared['manifest']} does not declare its hooks: "
                        f"missing {'.'.join(declared['key'])} for {hooks['file']}")
                value = value[key]
            listed = [value] if isinstance(value, str) else value
            require(hooks["file"] in {Path(entry).as_posix().removeprefix("./") for entry in listed},
                    f"{host}: {declared['manifest']} {'.'.join(declared['key'])} names {listed}, "
                    f"not the shipped {hooks['file']}")
        if file.suffix == ".json":
            wiring = json.loads(file.read_text())["hooks"]
            seen = {JSON_EVENTS[event] for event in wiring}
            require(seen == set(row["events"]),
                    f"{host}: {hooks['file']} reports {sorted(seen)} but the capability table says "
                    f"{sorted(row['events'])}")


def load(path):
    require(path.is_file(), f"missing {path}")
    return json.loads(path.read_text())


def check_marketplace(tree, version, roles):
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
        check_package(family, package, version, roles, identities)
    omp = tree / "plugins/claude"
    for name in ("plugin.json", "package.json", "index.ts"):
        require((omp / name).is_file(), f"plugins/claude lacks {name} for Oh My Pi")
    check_hooks("omp", omp, omp / "index.ts")
    require(load(omp / "package.json")["version"] == version, "plugins/claude/package.json version differs")

    for catalog, url in ((".claude-plugin/marketplace.json", "miky107/haydn"),
                         (".agents/plugins/marketplace.json", "https://github.com/miky107/haydn.git")):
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
    version, roles, listing, rows = check_source(binary)
    print("\n".join(size_table(rows)))
    descriptions = {name: frontmatter(SOURCE / f"skills/{name}/SKILL.md")[0]["description"]
                    for name in skill_manifest()[1]}
    manifest = skill_manifest()[1]
    routers = {name for name, entry in manifest.items() if entry["type"] == "router"}
    for score, left, right in description_overlaps(descriptions, routers=routers):
        warn(f"descriptions of {left} and {right} overlap {score:.2f} (above {OVERLAP_THRESHOLD}); "
             "the trigger evals decide whether they collide")
    print(f"listing {listing} of {skill_manifest()[0]['listing']} characters")
    found = check_packages(Path(args.dist), version, roles)
    if args.marketplace:
        check_marketplace(Path(args.marketplace), version, roles)
        found.append("marketplace")
    if skipped := [host for host in UNLINTED_HOSTS if host in PACKAGES]:
        warn(f"hosts not linted for tool names (no cited source): {', '.join(skipped)}")
    for message in WARNINGS:
        print(f"warning: {message}", file=sys.stderr)
    print(f"Verified the core boundary, the plugin source ({listing} characters of skill listing), "
          f"and {len(found)} package(s): {', '.join(found) or 'none'}.")


if __name__ == "__main__":
    try:
        main()
    except ValueError as error:
        print(error, file=sys.stderr)
        sys.exit(1)
