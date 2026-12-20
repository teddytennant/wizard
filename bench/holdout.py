"""Run the frozen upstream repair comparison on local git archives."""

import argparse
from concurrent.futures import ThreadPoolExecutor
import json
from pathlib import Path
import shutil
import subprocess as sp
import tempfile
import time

import better


RUST = Path(sp.check_output(["rustc", "--print", "sysroot"], text=True).strip())
TASKS = ["cpp1", "cpp2", "py1", "py2", "rs1", "rs2", "ts1", "ts2"]
ARMS = ["control", "direct", "codex", "freehand"]
SUFFIX = "\nFix the bug in this checkout and verify your change. Work only in this directory. No network."


def check(tree, hidden, log):
    start = time.monotonic()
    with tempfile.TemporaryDirectory() as tmp, log.open("wb") as output:
        copy = Path(tmp) / "copy"
        shutil.copytree(tree, copy, symlinks=True)
        try:
            result = sp.run(
                [
                    shutil.which("bwrap") or "bwrap",
                    "--die-with-parent",
                    "--unshare-all",
                    "--ro-bind",
                    "/nix",
                    "/nix",
                    "--ro-bind",
                    "/run/current-system",
                    "/run/current-system",
                    "--ro-bind",
                    "/bin",
                    "/bin",
                    "--tmpfs",
                    "/home",
                    "--tmpfs",
                    "/tmp",
                    "--proc",
                    "/proc",
                    "--dev",
                    "/dev",
                    "--bind",
                    copy,
                    "/work",
                    "--ro-bind",
                    RUST,
                    "/rust",
                    "--ro-bind",
                    hidden,
                    "/hidden",
                    "--chdir",
                    "/work",
                    "sh",
                    "/hidden/check.sh",
                ],
                env={
                    "PATH": "/run/current-system/sw/bin:/bin",
                    "HOME": "/tmp",
                    "LANG": "C.UTF-8",
                },
                timeout=90,
                stdout=output,
                stderr=sp.STDOUT,
            )
        except sp.TimeoutExpired:
            return False, round(time.monotonic() - start, 2), True
    return result.returncode == 0, round(time.monotonic() - start, 2), False


def validate(case):
    for name in ("base", "fixed"):
        tree = case / name
        if (tree / ".git").exists() or any(
            p.is_symlink() and not p.resolve().is_relative_to(tree)
            for p in tree.rglob("*")
        ):
            raise ValueError(f"nonportable archive: {tree}")
        passed, _, timeout = check(tree, case / "hidden", case / f"{name}.log")
        if timeout or passed != (name == "fixed"):
            raise ValueError(f"check failed validation: {tree}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ["cases", "out", "candidate", "freehand", "freehand_deps"]:
        parser.add_argument(name, type=Path)
    args = parser.parse_args()
    args.cases = args.cases.resolve()
    args.out = args.out.resolve()
    args.candidate = args.candidate.resolve(strict=True)
    args.rust = RUST
    args.timeout = 300
    args.models = ["gpt"]
    args.tasks = TASKS
    args.arms = ARMS
    args.repeat = 1
    args.paired = True
    args.shared_notes = True  # Trust existing project instructions in FreeHand.
    args.seed = 2401
    args.out.mkdir(mode=0o700)

    def prepare(task, work):
        case = args.cases / task
        shutil.copytree(case / "base", work, symlinks=True)
        prompt = json.loads((case / "case.json").read_text())["prompt"] + SUFFIX
        return prompt, lambda: check(work, case / "hidden", work.parent / "grade")

    def run_block(block):
        for job in block:
            better.run(args, job, prepare)

    with ThreadPoolExecutor(4) as pool:
        list(pool.map(validate, [args.cases / t for t in TASKS]))
        list(pool.map(run_block, better.job_blocks(args)))


if __name__ == "__main__":
    main()
