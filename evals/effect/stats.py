"""Paired statistics, all deterministic.

The unit is the task: runs of one task share a repository, a prompt and a hidden
test, so they are not independent. Intervals come from a percentile bootstrap that
resamples tasks (clusters) with replacement; the random stream is seeded from the
plan's seed and a label, so the same runs give the same interval.
"""
import hashlib
import math
import random


def stream(seed, label):
    return random.Random(int(hashlib.sha256(f"{seed}:{label}".encode()).hexdigest()[:16], 16))


def bootstrap(clusters, statistic, resamples, seed, label, alpha=0.05, max_dropped=0.05):
    """`statistic` of `clusters` resampled with replacement. A resample where the
    statistic is undefined (None) is dropped; if more than `max_dropped` are, the
    interval is not estimable. Returns {"lo", "hi", "dropped", "resamples"}."""
    rng, n, values, dropped = stream(seed, label), len(clusters), [], 0
    if n == 0:
        return {"lo": None, "hi": None, "dropped": 0, "resamples": resamples}
    for _ in range(resamples):
        value = statistic([clusters[int(rng.random() * n)] for _ in range(n)])
        if value is None:
            dropped += 1
        else:
            values.append(value)
    if not values or dropped > resamples * max_dropped:
        return {"lo": None, "hi": None, "dropped": dropped, "resamples": resamples}
    values.sort()
    low = values[int(alpha / 2 * len(values))]
    high = values[min(len(values) - 1, math.ceil((1 - alpha / 2) * len(values)) - 1)]
    return {"lo": low, "hi": high, "dropped": dropped, "resamples": resamples}


def tail(discordant, at_least):
    """P(X >= at_least) for X ~ Binomial(discordant, 1/2)."""
    return sum(math.comb(discordant, k) for k in range(at_least, discordant + 1)) / 2 ** discordant


def mcnemar_exact(b, c):
    """Two-sided exact p-value for b and c discordant pairs in each direction."""
    discordant = b + c
    return 1.0 if discordant == 0 else min(1.0, 2 * tail(discordant, max(b, c)))


def minimum_detectable(pairs, discordant, alpha=0.05):
    """The smallest paired difference (a fraction of `pairs`) that the exact sign
    test on `discordant` pairs could call significant at `alpha`, or None when no
    split of that many discordant pairs would be."""
    if pairs <= 0:
        return None
    for lead in range(discordant % 2, discordant + 1, 2):
        if lead and min(1.0, 2 * tail(discordant, (discordant + lead) // 2)) <= alpha:
            return lead / pairs
    return None


def paired_binary(by_task, resamples, seed, label, alpha=0.05):
    """`by_task` maps a task to its (a, b) outcome pairs, each 0 or 1. The
    difference is arm a minus arm b over all pairs; its interval resamples tasks."""
    clusters = [(sum(a - b for a, b in pairs), len(pairs)) for pairs in by_task.values() if pairs]
    pairs = sum(size for _, size in clusters)
    lead_a = sum(1 for items in by_task.values() for a, b in items if a > b)
    lead_b = sum(1 for items in by_task.values() for a, b in items if b > a)
    result = {"pairs": pairs, "tasks": len(clusters),
              "k_a": sum(a for items in by_task.values() for a, _ in items),
              "k_b": sum(b for items in by_task.values() for _, b in items),
              "a_only": lead_a, "b_only": lead_b, "discordant": lead_a + lead_b,
              "diff": None, "lo": None, "hi": None, "dropped": 0, "resamples": resamples, "p": None, "mdd": None}
    if pairs == 0:
        return result
    result["diff"] = (lead_a - lead_b) / pairs
    result["p"] = mcnemar_exact(lead_a, lead_b)
    result["mdd"] = minimum_detectable(pairs, lead_a + lead_b, alpha)
    interval = bootstrap(clusters, lambda s: sum(x for x, _ in s) / sum(y for _, y in s), resamples, seed, label, alpha)
    result.update({"lo": interval["lo"], "hi": interval["hi"], "dropped": interval["dropped"]})
    return result


def paired_mean(by_task, resamples, seed, label, alpha=0.05):
    """The mean of (a - b) over pairs of numbers, with a task-cluster interval."""
    clusters = [(sum(a - b for a, b in pairs), len(pairs), sum(a for a, _ in pairs), sum(b for _, b in pairs))
                for pairs in by_task.values() if pairs]
    count = sum(c[1] for c in clusters)
    result = {"pairs": count, "tasks": len(clusters), "sum_a": sum(c[2] for c in clusters),
              "sum_b": sum(c[3] for c in clusters), "diff": None, "lo": None, "hi": None}
    if count == 0:
        return result
    result["diff"] = sum(c[0] for c in clusters) / count
    interval = bootstrap(clusters, lambda s: sum(c[0] for c in s) / sum(c[1] for c in s), resamples, seed, label, alpha)
    result.update({"lo": interval["lo"], "hi": interval["hi"]})
    return result


def cost_ratio(by_task, resamples, seed, label, alpha=0.05):
    """Cost per verified fix of arm a over arm b. `by_task` maps a task to
    (cost_a, fixes_a, cost_b, fixes_b) sums; a resample where either arm fixed
    nothing has no ratio and is dropped."""
    clusters = list(by_task.values())
    totals = [sum(c[i] for c in clusters) for i in range(4)]
    per_fix = lambda cost, fixes: cost / fixes if fixes else None
    result = {"tasks": len(clusters), "a": per_fix(totals[0], totals[1]), "b": per_fix(totals[2], totals[3]),
              "ratio": None, "lo": None, "hi": None}

    def statistic(sample):
        sums = [sum(c[i] for c in sample) for i in range(4)]
        return None if not sums[1] or not sums[3] or not sums[2] else (sums[0] / sums[1]) / (sums[2] / sums[3])

    if not clusters:
        return result
    result["ratio"] = statistic(clusters)
    interval = bootstrap(clusters, statistic, resamples, seed, label, alpha)
    result.update({"lo": interval["lo"], "hi": interval["hi"]})
    return result
