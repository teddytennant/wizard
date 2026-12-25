"""Have a model write src/agent/kernel.rs from core.py, and keep the fastest one that is exactly right.

    python3 lab/codegen/codegen.py [-n 3] [--model MODEL] [--max-usd USD] [--dry-run]

Each attempt is a `lab run` on a copy of the few files it needs, with prompt.md as the task. Its kernel.rs is then put in a
fresh copy, so nothing else it changed counts, and check.py judges it there with seeds it has not seen. The winner replaces
kernel.rs here only if it beats the one that is there. Read the diff if you like, then `cargo test kernel`.
"""
import argparse
import concurrent.futures
import json
import os
import random
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
KERNEL = "src/agent/kernel.rs"
FILES = [KERNEL, "src/headless/harness.rs", "tests/fixtures/kernel.jsonl", "lab/lab", "lab/codegen"]
HEADER = """//! Generated from lab/lab/core.py by lab/codegen. Do not edit: change core.py and generate it again.
//!
//! A log of events in, what to do next out, with no IO, clock or async. Every action is the same bytes as
//! core.py's; how it gets there is its own affair. `lab/codegen/check.py` holds it to that, and `cargo test`
//! does on the cases in tests/fixtures/kernel.jsonl.
"""
# Better by less than this is the clock's noise.
MARGIN = 0.97


def copy(to: Path):
    for name in FILES:
        source, target = ROOT / name, to / name
        target.parent.mkdir(parents=True, exist_ok=True)
        if source.is_dir():
            shutil.copytree(source, target, ignore=shutil.ignore_patterns("__pycache__", "target"))
        else:
            shutil.copy2(source, target)


def attempt(folder: Path, args) -> dict:
    """What `lab run --json` says of one attempt in `folder`."""
    copy(folder)
    limits = ["--max-usd", str(args.max_usd), "--max-time", args.max_time]
    model = [f"--{key}={value}" for key in ("model", "provider") if (value := getattr(args, key))]
    done = subprocess.run([sys.executable, "-m", "lab", "run", str(HERE / "prompt.md"), "--dir", str(folder), "--json", "--quiet", *limits, *model,
                           "--check", "python3 lab/codegen/check.py --fuzz 500"],
                          env={**os.environ, "PYTHONPATH": str(ROOT / "lab")}, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, text=True)
    return json.loads(done.stdout.splitlines()[-1]) if done.stdout.strip() else {"id": "", "status": "could not run", "usd": 0}


def judge(kernel: Path, folder: Path, args, seed: int) -> tuple:
    """Microseconds, or None, and what check.py found, in a line. In a fresh copy: only kernel.rs is the attempt's."""
    copy(folder)
    shutil.copyfile(kernel, folder / KERNEL)
    done = subprocess.run([sys.executable, str(folder / "lab/codegen/check.py"), "--fuzz", str(args.fuzz), "--seed", str(seed)],
                          stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    found = re.search(r"^(\d+) microseconds", done.stdout, re.M)
    shutil.rmtree(folder / "lab/codegen/target", ignore_errors=True)
    said = next((line for line in done.stdout.splitlines() if re.match(r"wrong: |\d+ microseconds", line)), "check.py failed")
    return float(found[1]) if done.returncode == 0 and found else None, said


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("-n", type=int, default=3, help="attempts at once (3)")
    parser.add_argument("--model", help="default: $LAB_MODEL, or Wizard's")
    parser.add_argument("--provider")
    parser.add_argument("--max-usd", type=float, default=5, help="for each attempt (5)")
    parser.add_argument("--max-time", default="60m", help="for each attempt (60m)")
    parser.add_argument("--fuzz", type=int, default=20000, help="made-up logs the winner has to agree on (20000)")
    parser.add_argument("--dry-run", action="store_true", help="say what would replace kernel.rs, and leave it")
    args = parser.parse_args()
    seed = random.SystemRandom().randrange(1, 1 << 30)
    with tempfile.TemporaryDirectory(prefix="codegen-", ignore_cleanup_errors=True) as scratch:
        work = Path(scratch)
        now, said = judge(ROOT / KERNEL, work / "now", args, seed)
        print(f"now: {said}", flush=True)
        folders = [work / f"attempt{i + 1}" for i in range(args.n)]
        with concurrent.futures.ThreadPoolExecutor(args.n) as pool:
            infos = list(pool.map(lambda folder: attempt(folder, args), folders))
        # One at a time, so that they do not take the machine from each other.
        best, winner = now, None
        for folder, info in zip(folders, infos):
            took, said = judge(folder / KERNEL, work / f"judge-{folder.name}", args, seed)
            print(f"{folder.name} ({info['id']}, {info['status']}, ${info.get('usd') or 0:.2f}): {said}", flush=True)
            if took and (best is None or took < best * MARGIN):
                best, winner = took, folder
        if not winner:
            print("none is faster than the one there is" if now else "none is right")
            return 1
        source = HEADER + re.sub(r"\A(//!.*\n)*", "", (winner / KERNEL).read_text(encoding="utf-8"))
        if args.dry_run:
            print(f"{winner.name} would replace {KERNEL}")
            return 0
        (ROOT / KERNEL).write_text(source, encoding="utf-8")
        subprocess.run(["rustfmt", "--edition", "2024", str(ROOT / KERNEL)], check=False)
        print(f"{winner.name} is now {KERNEL}" + (f", {now / best:.1f} times as fast as the last one" if now else ""))
        return 0


if __name__ == "__main__":
    sys.exit(main())
