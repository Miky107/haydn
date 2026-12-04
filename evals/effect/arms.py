"""The arms an experiment declares, and the plugin directory each one runs with.

    full         Haydn installed (the packaged plugin).
    none         no plugin.
    placebo      the same skill files, each body replaced by neutral text of equal
                 length, generated deterministically from the real files; the
                 frontmatter is kept, so routing still happens. Haydn's hooks and
                 executables are removed, so the arm cannot run Haydn.
    one-line     no plugin; the task prompt ends with ONE_LINE.
    noise:ARM    a second, independent run of ARM, to measure the noise floor.
    ablation:ID  the plugin with a skill or a section removed (`effect ablate`).
    text:NAME=DIR  the project's own agent text changed: before the run, DIR/<task id>.patch
                 is applied to the task's worktree and becomes the base the run is scored
                 against, so the patch is never counted as the agent's change. A task
                 with no patch in DIR runs unchanged. No plugin: it is a condition of the
                 text (pruned, pruned plus enforcement), not of Haydn.
"""
import hashlib
import json
from pathlib import Path
import re
import shutil
import tempfile

from . import home as store, worktree

ONE_LINE = "Make the smallest change that fixes the issue, and nothing more."
KINDS = ("full", "none", "placebo", "one-line")
FRONTMATTER = re.compile(r"\A---\n.*?\n---\n", re.S)
NEUTRAL = ("a to of in on at as by an it is be we or no so up he me do go my "
           "the and for are but not you all can had her was one our out day get has him his how man new now old see "
           "two way who boy did its let put say she too use "
           "that with have this will your from they know want been good much some time "
           "river quiet bridge stone small birds green light water hills calm "
           "morning distant spreads across moving gentle meadow "
           "evening shadows between mountain valleys autumn leaves "
           "lanterns drifting quietly harbour windows overhead").split()
EXTRA_BYTES = {2: "é", 3: "—", 4: "𝄞"}


class ArmError(ValueError):
    pass


def split(text):
    match = FRONTMATTER.match(text)
    return (text[:match.end()], text[match.end():]) if match else ("", text)


def pool():
    by_length = {}
    for word in NEUTRAL:
        by_length.setdefault(len(word), []).append(word)
    return by_length


def neutral_word(length, seed, index, words):
    options = words.get(length)
    if options:
        return options[int(hashlib.sha256(f"{seed}:{index}".encode()).hexdigest(), 16) % len(options)]
    pieces, total, step = [], 0, 0
    while total < length:
        longest = max(words)
        piece = words[longest][int(hashlib.sha256(f"{seed}:{index}:{step}".encode()).hexdigest(), 16) % len(words[longest])]
        pieces.append(piece)
        total += len(piece)
        step += 1
    return "".join(pieces)[:length]


def neutralize(body):
    """Text with `body`'s whitespace and word lengths, in characters and in UTF-8
    bytes, built from a fixed neutral vocabulary and a hash of `body` alone."""
    seed = hashlib.sha256(body.encode("utf-8")).hexdigest()
    words, index = pool(), 0

    def replace(match):
        nonlocal index
        original = match.group(0)
        word = list(neutral_word(len(original), seed, index, words))
        index += 1
        for position, char in enumerate(original):
            size = len(char.encode("utf-8"))
            if size > 1:
                word[position] = EXTRA_BYTES[size]
        return "".join(word)

    return re.sub(r"\S+", replace, body)


def bodies(root):
    """Markdown files the model reads: skills and roles, references included."""
    for folder in ("skills", "agents"):
        yield from sorted((Path(root) / folder).rglob("*.md")) if (Path(root) / folder).is_dir() else ()


def placebo(source, destination):
    """Copy the plugin at `source` to `destination` with every body replaced."""
    shutil.copytree(source, destination, symlinks=True)
    for path in bodies(destination):
        head, body = split(path.read_text(encoding="utf-8"))
        path.write_text(head + neutralize(body), encoding="utf-8")
    shutil.rmtree(Path(destination) / "libexec", ignore_errors=True)
    for scripts in sorted(Path(destination).glob("skills/*/scripts")):
        shutil.rmtree(scripts)
    hooks = Path(destination) / "hooks" / "hooks.json"
    if hooks.is_file():
        hooks.write_text('{"hooks": {}}\n', encoding="utf-8")


def slug(text):
    return re.sub(r"[^a-z0-9]+", "-", text.lower()).strip("-")


def remove_section(text, heading):
    """`text` without the section under `heading` (through the next heading of the
    same or a higher level, ignoring fenced code), and how many sections matched."""
    lines, kept, matched, skipping, fence = text.split("\n"), [], 0, None, False
    for line in lines:
        if line.lstrip().startswith("```"):
            fence = not fence
        found = None if fence else re.match(r"^(#{1,6})\s+(.*?)\s*#*\s*$", line)
        if found and skipping is not None and len(found.group(1)) <= skipping:
            skipping = None
        if found and skipping is None and found.group(2) == heading:
            skipping, matched = len(found.group(1)), matched + 1
        if skipping is None:
            kept.append(line)
    return "\n".join(kept), matched


def ablate(source, destination, skill, section=None):
    """Copy the plugin with `skill` (or one `section` of it) removed. Returns the
    characters removed."""
    skill_dir = Path(source) / "skills" / skill
    if not skill_dir.is_dir():
        raise ArmError(f"the plugin has no skill {skill!r}")
    shutil.copytree(source, destination, symlinks=True)
    target = Path(destination) / "skills" / skill
    if section is None:
        removed = sum(len(path.read_text(encoding="utf-8")) for path in target.rglob("*.md"))
        shutil.rmtree(target)
        return removed
    matches, removed = [], 0
    for path in sorted(target.rglob("*.md")):
        before = path.read_text(encoding="utf-8")
        after, count = remove_section(before, section)
        if count:
            matches.append((path, after, len(before) - len(after), count))
    if sum(item[3] for item in matches) != 1:
        raise ArmError(f"{section!r} must name exactly one heading in {skill}; found "
                       f"{sum(item[3] for item in matches)}")
    path, after, removed, _ = matches[0]
    path.write_text(after, encoding="utf-8")
    return removed


def ablation_id(skill, section=None):
    return slug(skill) + (f"--{slug(section)}" if section else "")


def ablation_dir(root, identifier):
    return Path(root) / "ablations" / identifier


def build_ablation(package, root, skill, section=None):
    """Build and record an ablation arm under the home. Returns its record."""
    identifier = ablation_id(skill, section)
    directory = ablation_dir(root, identifier)
    if directory.exists():
        shutil.rmtree(directory)
    directory.parent.mkdir(parents=True, exist_ok=True)
    removed = ablate(package, directory / "plugin", skill, section)
    record = {"id": identifier, "skill": skill, "section": section, "removed_chars": removed,
              "package_hash": store.tree_hash(package), "plugin_hash": store.tree_hash(directory / "plugin"),
              "plugin": str(directory / "plugin")}
    store.write_json(directory / "arm.json", record, [root])
    return record


def parse(text, root):
    """An arm spec from a command-line word: full, none, placebo, one-line,
    noise:ARM, ablation:ID or text:NAME=DIR. `noise` is resolved against the other specs later."""
    kind, _, rest = text.partition(":")
    if kind in KINDS and not rest:
        return {"name": kind, "kind": kind}
    if kind == "noise" and rest:
        return {"name": f"{rest}-noise", "kind": "noise", "of": rest}
    if kind == "text" and "=" in rest:
        name, _, directory = rest.partition("=")
        if not (name and Path(directory).is_dir()):
            raise ArmError(f"text arm {text!r}: use text:NAME=DIR with DIR holding one TASK-ID.patch per task")
        return {"name": f"text-{name}", "kind": "text", "patches": str(Path(directory).resolve())}
    if kind == "ablation" and rest:
        record = ablation_dir(root, rest) / "arm.json"
        if not record.is_file():
            raise ArmError(f"no ablation {rest!r}: run `effect ablate` first")
        data = json.loads(record.read_text(encoding="utf-8"))
        return {"name": f"ablation-{rest}", "kind": "ablation", "ablation": rest,
                "plugin": data["plugin"], "plugin_hash": data["plugin_hash"]}
    raise ArmError(f"unknown arm {text!r}: use full, none, placebo, one-line, noise:ARM, ablation:ID or text:NAME=DIR")


def resolve(texts, package, root):
    """Arm specs for an experiment, each carrying the hash of the plugin tree it
    runs with, so a changed plugin invalidates the plan."""
    specs = [parse(text, root) for text in texts]
    names = [spec["name"] for spec in specs]
    if len(set(names)) != len(names):
        raise ArmError(f"duplicate arm in {names}")
    by_name = {spec["name"]: spec for spec in specs}
    for spec in specs:
        if spec["kind"] == "noise":
            base = by_name.get(spec["of"])
            if base is None or base["kind"] == "noise":
                raise ArmError(f"noise:{spec['of']} needs {spec['of']} declared as a real arm")
    if any(spec["kind"] in ("full", "placebo") for spec in specs) and not (Path(package) / "skills").is_dir():
        raise ArmError(f"package the plugin first (python3 scripts/package.py claude): no skills in {package}")
    for spec in specs:
        base = by_name[spec["of"]] if spec["kind"] == "noise" else spec
        spec["haydn"] = base["kind"] in ("full", "ablation")
        if base["kind"] == "text":
            spec["patches"], spec["patches_hash"] = base["patches"], patches_hash(base["patches"])
        spec["suffix"] = ONE_LINE if base["kind"] == "one-line" else ""
        if base["kind"] == "full":
            spec["plugin_hash"] = store.tree_hash(package)
        elif base["kind"] == "placebo":
            spec["plugin_hash"] = placebo_hash(package)
        elif base["kind"] == "ablation":
            spec["plugin"], spec["plugin_hash"] = base["plugin"], base["plugin_hash"]
        else:
            spec["plugin_hash"] = None
    return specs


def patches_hash(directory):
    return store.tree_hash(directory)


def apply_text(spec, task_id, directory, base):
    """Apply this arm's patch for the task and return what the run is scored
    against: the patched tree (a tree hash), or `base` when the arm changes nothing."""
    source = spec.get("patches")
    if not source:
        return base
    patch = Path(source) / f"{task_id}.patch"
    if not patch.is_file():
        return base
    worktree.git(directory, "apply", "--whitespace=nowarn", str(patch))
    worktree.git(directory, "add", "-A")
    return worktree.git(directory, "write-tree").strip()


def placebo_hash(package):
    with tempfile.TemporaryDirectory(prefix="haydn-effect-placebo-") as directory:
        placebo(package, Path(directory) / "plugin")
        return store.tree_hash(Path(directory) / "plugin")


def plugin_dir(spec, package, root):
    """The plugin directory this arm runs with (built if needed), or None. The
    tree is checked against the hash the plan recorded."""
    kind = spec["kind"]
    if spec["plugin_hash"] is None:
        return None
    if kind == "ablation" or (kind == "noise" and spec.get("plugin")):
        path = Path(spec["plugin"])
    elif kind == "full" or (kind == "noise" and spec["haydn"]):
        path = Path(package)
    else:
        path = Path(root) / "arms" / spec["plugin_hash"]
        if not path.is_dir():
            temporary = Path(root) / "arms" / f".{spec['plugin_hash']}.building"
            shutil.rmtree(temporary, ignore_errors=True)
            temporary.parent.mkdir(parents=True, exist_ok=True)
            placebo(package, temporary)
            temporary.rename(path)
    if store.tree_hash(path) != spec["plugin_hash"]:
        raise ArmError(f"arm {spec['name']}: the plugin tree {path} no longer matches the plan")
    return path


def final_prompt(spec, prompt):
    return f"{prompt}\n\n{spec['suffix']}" if spec.get("suffix") else prompt


def current_hash(spec, package):
    """The hash the plugin tree this arm would run with has now."""
    base = spec["kind"] == "noise" and spec.get("of")
    if spec["plugin_hash"] is None:
        return None
    if spec.get("plugin"):
        return store.tree_hash(spec["plugin"])
    if spec["kind"] == "full" or (base and spec["haydn"]):
        return store.tree_hash(package)
    return placebo_hash(package)
