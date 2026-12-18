"""Probe prefix reuse with a long suffix behind one disposable result."""

import argparse
from pathlib import Path
from concurrent.futures import ThreadPoolExecutor
from better import run, TASKS


def probe(args, n):
    for action in ("keep", "forget") if n % 2 else ("forget", "keep"):
        key = f"{action}{n}"
        decision = (
            "list again, keep all results"
            if action == "keep"
            else "forget just the first execute result (oldest, last in list)"
        )
        TASKS[key] = (
            f"""This is a live tool sequence test. One tool per turn. Never combine steps.
First run python3 solution.py 0 using execute. Repeat in separate calls for arguments 1, 2, 3, 4 and 5 in order. Do not analyze the hex outputs. Then use compact action=list. Then use compact to {decision}. Then run echo 1, echo 2, echo 3, echo 4, echo 5 in five separate execute calls. Finally use execute to run: echo 'x=42' > solution.py && python3 -c 'from solution import x; assert x==42'
Answer done. No other calls.""",
            f"import random,sys\nprint(random.Random({n * 100 + 150}+int(sys.argv[1])).randbytes(4500).hex())\n",
            "from solution import x; assert x==42",
        )
        run(args, ("gpt", "prompt", key, n))


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("out", type=Path)
    p.add_argument("--candidate", type=Path, required=True)
    p.add_argument("--timeout", type=int, default=300)
    args = p.parse_args()
    args.out = args.out.resolve()
    args.candidate = args.candidate.resolve(strict=True)
    args.out.mkdir(mode=0o700)
    with ThreadPoolExecutor(2) as pool:
        list(pool.map(lambda n: probe(args, n), range(4)))
