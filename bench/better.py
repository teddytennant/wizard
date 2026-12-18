"""Run the same repair tasks under stock Wizard, candidate variants and Codex."""

import argparse
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import random
import shutil
import signal
import subprocess as sp
import sys
import tempfile
import time

from better_tasks import TASKS

# Uncached, read, write, output dollars per million short-context tokens.
MODELS = {
    "gpt": (
        "chatgpt",
        "chatgptoauth",
        "gpt-6.3-astra",
        "https://chatgpt.com/backend-api/codex",
        (8, 0.4, 10, 40),
    ),
    "grok": ("xai", "xaioauth", "grok-4.7", "https://api.x.ai/v1", (2, 0.5, 2, 6)),
    "opus": ("claude-code", "claudecode", "claude-opus-5-5", "", (4, 0.2, 5, 20)),
}
# Independent switches: descriptive prompt, deferred tools, resource meter.
ARMS = {
    "stock": "000",
    "control": "000",
    "prompt": "100",
    "tools": "010",
    "both": "110",
    "meter": "101",
    "all": "111",
    "codex": "000",
}
FLAGS = ["WIZARD_DESCRIPTIVE_PROMPT", "WIZARD_MINIMAL_TOOLS", "WIZARD_RESOURCE_METER"]


def usage(log, codex):
    rows = []
    for line in log.read_bytes().splitlines():
        try:
            event = json.loads(line)
        except (ValueError, UnicodeError):
            continue
        if isinstance(event, dict):
            rows.append(event)
    for row in reversed(rows):
        u = row.get("usage")
        if not u:
            continue
        if codex and row.get("type") == "turn.completed":
            read = u.get("cached_input_tokens", 0)
            write = u.get("cache_write_input_tokens", 0)
            return [
                u["input_tokens"] - read - write,
                read,
                write,
                u["output_tokens"],
            ], True
        if not codex and row.get("type") == "result":
            return [
                u.get(k, 0)
                for k in (
                    "input_tokens",
                    "cache_read_input_tokens",
                    "cache_creation_input_tokens",
                    "output_tokens",
                )
            ], not row.get("is_error")
    return None, False


def run(args, job):
    family, arm, task, trial = job
    name, kind, model, url, rates = MODELS[family]
    prompt, starter, tests = TASKS[task]
    root = args.out / f"{family}-{arm}-{task}-{trial}"
    root.mkdir(mode=0o700)
    work = root / "work"
    work.mkdir()
    files = starter if isinstance(starter, dict) else {"solution.py": starter}
    for path, source in files.items():
        (work / path).write_text(source)
    if getattr(args, "project_notes", False):
        docs = Path(__file__).resolve().parents[1] / "docs"
        text = (
            b"# Project reference, no actions required\n"
            + (docs / "usage.md").read_bytes()
            + (docs / "hooks.md").read_bytes()
        )
        (work / "CLAUDE.md").write_bytes(text[:47831].decode("utf8", "ignore").encode())
    prompt += f"\nWork only in this directory. Use Python 3 standard library. Change only {', '.join(files)}. Verify your work. No network."
    env = {
        k: v
        for k, v in os.environ.items()
        if k in ("PATH", "LANG", "HOME", "USER", "SSL_CERT_FILE", "NIX_SSL_CERT_FILE")
    }
    env["PATH"] = "/tmp/bin:" + env["PATH"]
    home = Path.home()
    box = [
        "bwrap",
        "--die-with-parent",
        "--unshare-pid",
        "--ro-bind",
        "/",
        "/",
        "--tmpfs",
        "/tmp",
        "--tmpfs",
        "/home",
        "--dir",
        home,
        "--proc",
        "/proc",
        "--dev",
        "/dev",
        "--bind",
        work,
        "/tmp/work",
        "--chdir",
        "/tmp/work",
    ]
    codex = arm == "codex"
    if codex:
        box += [
            "--ro-bind",
            home / ".codex/auth.json",
            home / ".codex/auth.json",
            "--ro-bind",
            Path(shutil.which("codex")).resolve().parent,
            "/tmp/bin",
        ]
        cmd = [
            "codex",
            "exec",
            "--ignore-user-config",
            "--ephemeral",
            "--json",
            "--skip-git-repo-check",
            "-s",
            "workspace-write",
            "-m",
            model,
            "-c",
            'model_reasoning_effort="low"',
            prompt,
        ]
    else:
        state = root / "state"
        state.mkdir(mode=0o700)
        env.update(zip(FLAGS, ARMS[arm]))
        env["WIZARD_HOME"] = "/tmp/state"
        box += ["--bind", state, "/tmp/state"]
        (state / "config.toml").write_text(f'''active_provider = "{name}"
model = "{model}"
reasoning_effort = "low"
[[providers]]
name = "{name}"
kind = "{kind}"
model = "{model}"
base_url = "{url}"
''')
        if family != "opus":
            auth = f"{name}_oauth.json"
            box += ["--ro-bind", home / ".wizard" / auth, "/tmp/state/" + auth]
        else:
            box += [
                "--ro-bind",
                home / ".claude/.credentials.json",
                home / ".claude/.credentials.json",
                "--ro-bind",
                Path(shutil.which("claude")).resolve(),
                "/tmp/bin/claude",
            ]
        box += [
            "--ro-bind",
            args.stock if arm == "stock" else args.candidate,
            "/tmp/bin/wizard",
        ]
        cmd = [
            "wizard",
            "--provider",
            name,
            "--model",
            model,
            "--mode",
            "genie",
            "-p",
            prompt,
            "--output-format",
            "stream-json",
        ]
    log = root / "events"
    start = time.monotonic()
    with log.open("wb") as out, (root / "err").open("wb") as err:
        proc = sp.Popen(
            box + cmd,
            cwd=work,
            env=env,
            stdin=sp.DEVNULL,
            stdout=out,
            stderr=err,
            start_new_session=True,
        )
        try:
            rc = proc.wait(timeout=args.timeout)
        except sp.TimeoutExpired:
            os.killpg(proc.pid, signal.SIGKILL)
            proc.wait()
            rc = 124
    elapsed = round(time.monotonic() - start, 2)
    tokens, done = usage(log, codex)
    usd = (
        round(sum(x * y for x, y in zip(tokens, rates)) / 1e6, 6)
        if tokens and sum(tokens)
        else None
    )
    with tempfile.TemporaryDirectory() as d, (root / "grade").open("wb") as report:
        for path in files:
            src = work / path
            if not src.is_symlink() and src.is_file():
                shutil.copyfile(src, Path(d) / path)
        try:
            passed = (
                sp.run(
                    [
                        "bwrap",
                        "--unshare-all",
                        "--ro-bind",
                        "/",
                        "/",
                        "--tmpfs",
                        "/home",
                        "--tmpfs",
                        "/tmp",
                        "--proc",
                        "/proc",
                        "--dev",
                        "/dev",
                        "--ro-bind",
                        d,
                        "/tmp/check",
                        "--chdir",
                        "/tmp/check",
                        sys.executable,
                        "-E",
                        "-s",
                        "-c",
                        tests,
                    ],
                    env=env,
                    timeout=15,
                    stdout=report,
                    stderr=sp.STDOUT,
                ).returncode
                == 0
            )
        except sp.TimeoutExpired:
            passed = False
    row = dict(
        model=family,
        arm=arm,
        task=task,
        trial=trial,
        seconds=elapsed,
        tokens=tokens,
        usd=usd,
        rc=rc,
        done=done,
        passed=passed and done and rc == 0,
    )
    (root / "result.json").write_text(json.dumps(row))
    print(json.dumps(row), flush=True)


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("out", type=Path)
    p.add_argument("--stock", type=Path, required=True)
    p.add_argument("--candidate", type=Path, required=True)
    p.add_argument("--models", nargs="+", choices=MODELS, default=["gpt"])
    p.add_argument(
        "--arms",
        nargs="+",
        choices=ARMS,
        default=["stock", "control", "prompt", "meter", "tools", "both", "codex"],
    )
    p.add_argument(
        "--tasks", nargs="+", choices=TASKS, default=[t for t in TASKS if t != "ledger"]
    )
    p.add_argument(
        "--project-notes",
        action="store_true",
        help="Include a 47.8 KB CLAUDE.md made from public docs",
    )
    p.add_argument("--repeat", type=int, default=1)
    p.add_argument("--workers", type=int, default=2)
    p.add_argument("--timeout", type=int, default=180)
    args = p.parse_args()
    args.stock = args.stock.resolve(strict=True)
    args.candidate = args.candidate.resolve(strict=True)
    args.out = args.out.resolve()
    args.out.mkdir(mode=0o700)
    jobs = [
        (m, a, t, n)
        for m in args.models
        for a in args.arms
        if a != "codex" or m == "gpt"
        for t in args.tasks
        for n in range(args.repeat)
    ]
    random.Random(91).shuffle(jobs)
    with ThreadPoolExecutor(args.workers) as pool:
        list(pool.map(lambda job: run(args, job), jobs))
