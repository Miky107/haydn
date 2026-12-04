#!/usr/bin/env python3
"""Each request must rank its own skill first, from the descriptions alone.

routing.json covers every skill in plugin/skills.toml except the internal ones,
which only the roles load.

A lexical approximation of how a host chooses a skill: it catches a
description that lacks the words people use, or one broad enough to take
another skill's requests. It does not measure what a model does; see
behavior.py for that.
"""
import json
import math
import re
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
STOP = set("a an and are as at be by can did do does for from how i if in is it its me my of on or our should that the this these those to use used uses we what when whether with you your de el la lo los las un una este esta esto para que como en y o si".split())


def words(text):
    found = []
    for word in re.findall(r"[a-záéíóúñü]+", text.lower()):
        if word in STOP:
            continue
        for suffix in ("ations", "ation", "ings", "ing", "ies", "es", "ed", "s"):
            if len(word) - len(suffix) >= 4 and word.endswith(suffix):
                word = word[: -len(suffix)]
                break
        found.append(word[:7])
    return found


def description(skill):
    header = skill.read_text(encoding="utf-8").split("---")[1]
    fields = dict(line.split(":", 1) for line in header.strip().splitlines())
    return fields["name"].strip(), fields["description"].strip()


def main():
    skills = dict(description(path) for path in sorted((ROOT / "plugin/skills").glob("*/SKILL.md")))
    manifest = tomllib.loads((ROOT / "plugin/skills.toml").read_text(encoding="utf-8"))["skills"]
    routed = {name for name, entry in manifest.items() if entry["type"] != "internal"}
    terms = {name: words(f"{name} {text}") for name, text in skills.items()}
    spread = {term: sum(term in set(t) for t in terms.values()) for t in terms.values() for term in t}
    weight = {term: math.log(1 + len(skills) / count) for term, count in spread.items()}

    def score(request, name):
        own = terms[name]
        return sum(weight[t] * own.count(t) / (own.count(t) + 1) for t in set(words(request)) if t in own)

    failures = []
    cases = json.loads((ROOT / "evals/routing.json").read_text(encoding="utf-8"))
    if set(cases) != routed:
        sys.exit(f"routing.json must cover exactly {sorted(routed)}")
    for expected, requests in cases.items():
        for request in requests:
            ranked = sorted(skills, key=lambda name: -score(request, name))
            if ranked[0] != expected or score(request, ranked[0]) == score(request, ranked[1]):
                failures.append(f"{request!r}: expected {expected}, ranked " +
                                ", ".join(f"{n} {score(request, n):.2f}" for n in ranked[:3]))
    total = sum(map(len, cases.values()))
    print(f"routing: {total - len(failures)}/{total} requests rank their skill first")
    for failure in failures:
        print("  " + failure)
    sys.exit(1 if failures else 0)


if __name__ == "__main__":
    main()
