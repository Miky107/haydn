"""Qualify a judge before its verdicts count.

Any LLM rubric the harness relies on, and the taste judge of ADR 0082, must
separate seeded good/bad pairs: shown in both orders, it has to prefer the good
diff. The rule is the one `haydn taste calibrate` applies (agreement of at least
0.8, at least 6 entries, both orders); Haydn's is Rust and this is Python, so the
constants are shared by agreement and this file names the source. Below the
bar a judge is "not qualified" and its verdicts are advisory only.

A judge is a callable `(rubric, request, a, b) -> "a" | "b" | "tie"`. `CommandJudge`
wraps a command that reads that as JSON on standard input and prints the verdict;
what the command does (a model call, a script) is the user's.
"""
import json
from pathlib import Path
import subprocess

from . import home as store

PAIRS = Path(__file__).resolve().parent / "judge_pairs.json"
MIN_ENTRIES = 6
AGREEMENT = 0.8


def load_pairs(path=PAIRS):
    return json.loads(Path(path).read_text(encoding="utf-8"))["pairs"]


class CommandJudge:
    def __init__(self, argv, timeout=300):
        self.argv, self.timeout = list(argv), timeout

    def __call__(self, rubric, request, a, b):
        payload = json.dumps({"rubric": rubric, "request": request, "a": a, "b": b})
        process = subprocess.run(self.argv, input=payload, capture_output=True, text=True, timeout=self.timeout)
        answer = process.stdout.strip().lower()
        return answer if process.returncode == 0 and answer in ("a", "b", "tie") else "tie"


def qualify(judge, rubric, name, pairs=None):
    """Both orders of every seeded pair. A verdict counts when it prefers the
    good diff; a tie or the bad diff does not. Returns the record to keep."""
    pairs = pairs if pairs is not None else load_pairs()
    verdicts = []
    for pair in pairs:
        for order, (a, b, expected) in (("good-first", (pair["good"], pair["bad"], "a")),
                                        ("bad-first", (pair["bad"], pair["good"], "b"))):
            answer = judge(rubric, pair["request"], a, b)
            verdicts.append({"pair": pair["id"], "order": order, "verdict": answer, "correct": answer == expected})
    correct = sum(v["correct"] for v in verdicts)
    agreement = correct / len(verdicts) if verdicts else 0.0
    reasons = []
    if len(pairs) < MIN_ENTRIES:
        reasons.append(f"{len(pairs)} seeded pairs, fewer than {MIN_ENTRIES}")
    if agreement < AGREEMENT:
        reasons.append(f"agreement {agreement:.2f} with the seeded verdicts, below {AGREEMENT}")
    return {"name": name, "rubric_hash": store.sha256_text(rubric), "pairs_hash": store.sha256_text(store.canonical(pairs)),
            "agreement": agreement, "verdicts_count": len(verdicts), "verdicts": verdicts,
            "qualified": not reasons, "reasons": reasons}


def path(root, name):
    return Path(root) / "judges" / f"{name}.json"


def save(root, record):
    store.write_json(path(root, record["name"]), record, [root])


def load(root, name):
    file = path(root, name)
    if not file.is_file():
        raise FileNotFoundError(f"no qualification for judge {name!r}: run `effect qualify` first")
    return json.loads(file.read_text(encoding="utf-8"))
