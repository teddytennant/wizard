"""Pool selected better-direct.jsonl batches and compare matched attempts."""

import argparse
from collections import defaultdict
import json
import math
from pathlib import Path
import random
from statistics import fmean


def load(paths, batches):
    pairs = defaultdict(dict)
    arms = {"direct"}
    for path in paths:
        with path.open() as source:
            for line in source:
                row = json.loads(line)
                if row["batch"] not in batches:
                    continue
                key = row["batch"], row["model"], row["task"], row["trial"]
                arm = row["arm"]
                if arm in pairs[key]:
                    raise ValueError(f"duplicate trial: {key} {arm}")
                if row.get("usd_missing") or row.get("usd_lower_bound"):
                    raise ValueError(f"incomplete cost: {key} {arm}")
                for field in ("usd", "seconds"):
                    value = row.get(field)
                    if type(value) not in (int, float) or not 0 <= value < math.inf:
                        raise ValueError(f"missing or invalid {field}: {key} {arm}")
                if not isinstance(row["passed"], bool):
                    raise ValueError(f"invalid passed: {key} {arm}")
                arms.add(arm)
                pairs[key][arm] = (100 * row["passed"], row["usd"], row["seconds"])

    missing = set(batches) - {key[0] for key in pairs}
    if missing:
        raise ValueError(f"missing batches: {sorted(missing)}")
    if len(arms) < 2:
        raise ValueError("need a comparison arm alongside direct")
    for key, pair in pairs.items():
        if absent := arms - pair.keys():
            raise ValueError(f"unmatched trial: {key} missing {sorted(absent)}")
    return pairs, sorted(arms - {"direct"})


def differences(pairs, arm):
    tasks = defaultdict(list)
    for (_, _, task, _), pair in pairs.items():
        tasks[task].append([x - y for x, y in zip(pair[arm], pair["direct"])])
    clusters = [tasks[t] for t in sorted(tasks)]

    def means(sample):
        # Keep every repeat, even if tasks have different attempt counts.
        rows = (row for cluster in sample for row in cluster)
        return tuple(map(fmean, zip(*rows)))

    rng = random.Random(91)
    draws = [means(rng.choices(clusters, k=len(clusters))) for _ in range(10_000)]
    for point, column in zip(means(clusters), zip(*draws)):
        values = sorted(column)
        yield point, values[250], values[9750]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("files", type=Path, nargs="+")
    parser.add_argument("--batches", nargs="+", required=True)
    args = parser.parse_args()
    try:
        pairs, others = load(args.files, args.batches)
    except (OSError, ValueError, KeyError, TypeError) as exc:
        parser.error(str(exc))

    n = len(pairs)
    print(f"{len({key[2] for key in pairs})} tasks, {n} matched trials")
    print("arm          attempts  passed  success   mean USD  mean seconds")
    for arm in ["direct", *others]:
        success, usd, seconds = map(fmean, zip(*(p[arm] for p in pairs.values())))
        passed = round(success * n / 100)
        print(f"{arm:12} {n:8} {passed:7} {success:7.2f}% {usd:10.6f} {seconds:13.2f}")

    print("\nArm minus direct [95% task bootstrap CI, 10,000 draws, seed 91]")
    for arm in others:
        print(arm)
        metrics = [("success (pp)", 2), ("USD", 6), ("seconds", 2)]
        for (label, digits), interval in zip(metrics, differences(pairs, arm)):
            point, lo, hi = (f"{x:+.{digits}f}" for x in interval)
            print(f"  {label:12} {point:>10} [{lo}, {hi}]")


if __name__ == "__main__":
    main()
