"""Run the same repair tasks under stock Wizard, candidate variants, Codex and FreeHand."""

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
from threading import Lock
import time

from better_tasks import TASKS as BASE
from challenge_tasks import TASKS as CHALLENGE
from final_tasks import TASKS as FINAL
from holdout_tasks import TASKS as HOLDOUT
from integration_tasks import TASKS as INTEGRATION
from layout_tasks import TASKS as LAYOUT
from codec_tasks import TASKS as CODEC
from query_tasks import TASKS as QUERY
from transaction_tasks import TASKS as TRANSACTION
from integrity_tasks import TASKS as INTEGRITY
from planner_tasks import TASKS as PLANNER
from replay_tasks import TASKS as REPLAY
from rules_tasks import RULES, TASKS as RULES_TASKS
from stream_tasks import TASKS as STREAM
from ordering_tasks import TASKS as ORDERING
from project_tasks import TASKS as PROJECT
from scale_tasks import TASKS as SCALE
from state_tasks import TASKS as STATE

TASKS = (
    BASE
    | CHALLENGE
    | HOLDOUT
    | FINAL
    | SCALE
    | STATE
    | INTEGRITY
    | PLANNER
    | REPLAY
    | STREAM
    | ORDERING
    | PROJECT
    | INTEGRATION
    | LAYOUT
    | TRANSACTION
    | RULES_TASKS
    | CODEC
    | QUERY
)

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
    "fast": "0001",
    "direct": "0001",
    "stock": "000",
    "control": "000",
    "prompt": "100",
    "tools": "010",
    "both": "110",
    "meter": "101",
    "all": "111",
    "codex": "000",
    "freehand": "000",
}
FLAGS = [
    "WIZARD_DESCRIPTIVE_PROMPT",
    "WIZARD_MINIMAL_TOOLS",
    "WIZARD_RESOURCE_METER",
    "WIZARD_FAST",
]


def usage(log, arm):
    terminal = "turn.completed" if arm == "codex" else "result"
    for line in reversed(log.read_bytes().splitlines()):
        try:
            row = json.loads(line)
        except (ValueError, UnicodeError):
            continue
        if not isinstance(row, dict) or row.get("type") != terminal:
            continue

        # The last terminal event determines completion, even without metering.
        if arm == "codex":
            done = True
        elif arm == "freehand":
            done = row.get("status") == "done"
        else:
            done = not row.get("is_error")

        u = row.get("usage")
        if not isinstance(u, dict):
            return None, done
        if arm == "codex":
            read = u.get("cached_input_tokens")
            write = u.get("cache_write_input_tokens", 0)
        elif arm == "freehand":
            read = u.get("cached_tokens")
            write = u.get("cache_write_tokens")
        else:
            read = u.get("cache_read_input_tokens")
            write = u.get("cache_creation_input_tokens")

        tokens = [u.get("input_tokens"), read, write, u.get("output_tokens")]
        if any(type(n) is not int or not 0 <= n < 2**64 for n in tokens):
            return None, done
        # Only Wizard reports uncached input separately.
        if arm in ("codex", "freehand"):
            if read + write > tokens[0]:
                return None, done
            tokens[0] -= read + write
        return tokens, done
    return None, False


def partial_usage(log):
    """Count completed Wizard responses once even when one contains multiple tools."""
    calls = {}
    for line in log.read_bytes().splitlines():
        try:
            row = json.loads(line)
        except (ValueError, UnicodeError):
            continue
        if not isinstance(row, dict) or row.get("type") != "assistant":
            continue
        msg = row.get("message")
        if not isinstance(msg, dict) or not isinstance(msg.get("id"), str):
            continue
        counts = msg.get("usage")
        if not isinstance(counts, dict):
            continue
        tokens = [
            counts.get(key)
            for key in (
                "input_tokens",
                "cache_read_input_tokens",
                "cache_creation_input_tokens",
                "output_tokens",
            )
        ]
        if msg["id"] and all(type(n) is int and 0 <= n < 2**64 for n in tokens):
            calls[msg["id"]] = tokens
    return list(map(sum, zip(*calls.values()))) or None


GRADE_LOCK = Lock()


def grade(work, files, tests, report):
    """Run isolated tests one job at a time, excluding lock wait from grade time."""
    with GRADE_LOCK:
        start = time.monotonic()
        with (
            tempfile.TemporaryDirectory() as d,
            report.open("wb") as out,
            tempfile.TemporaryFile() as completion,
        ):
            for path in files:
                src = work / path
                if not src.is_symlink() and src.is_file():
                    shutil.copyfile(src, Path(d) / path)
            # A solution can exit zero during import. Signal check completion
            # separately so ordinary stdout/stderr cannot fake or obscure it.
            fd = completion.fileno()
            marker = os.urandom(16)
            checks = tests + f"\nimport os; os.write({fd}, {marker!r})\n"
            timed_out = False
            try:
                result = sp.run(
                    [
                        # Find the launcher on the host, not on the grader's PATH.
                        shutil.which("bwrap") or "bwrap",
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
                        checks,
                    ],
                    pass_fds=(fd,),
                    env={"PATH": os.defpath, "HOME": "/tmp", "LANG": "C.UTF-8"},
                    timeout=15,
                    stdout=out,
                    stderr=sp.STDOUT,
                )
                passed = (
                    result.returncode == 0
                    and os.pread(fd, len(marker) + 1, 0) == marker
                )
            except sp.TimeoutExpired:
                passed = False
                timed_out = True
        return passed, round(time.monotonic() - start, 2), timed_out


def write_notes(work, shared, rules=""):
    docs = Path(__file__).resolve().parents[1] / "docs"
    text = (
        b"# Project reference, no actions required\n"
        + (docs / "usage.md").read_bytes()
        + (docs / "hooks.md").read_bytes()
    )
    # Codex allows 32 KiB. Wizard allows 40,000 bytes including its header,
    # and FreeHand allows 40,000 characters per file.
    filename, limit = ("AGENTS.md", 32 * 1024) if shared else ("CLAUDE.md", 47831)
    if rules:
        if not shared:
            raise ValueError("Project rules require shared notes")
        start = b"# Follow the repository conventions at the end of this file.\n\n"
        end = b"\n\n# Repository conventions\n\n" + rules.encode()
        room = limit - len(start) - len(end)
        if room < 0:
            raise ValueError("Project rules exceed the shared limit")
        reference = text[:room].decode("utf8", "ignore").encode()
        text = start + reference.ljust(room) + end
    (work / filename).write_bytes(text[:limit].decode("utf8", "ignore").encode())


def freehand_setup(shared_notes):
    # Executed inside bwrap. Set trust in the temporary home only after writing
    # the shell policy, since both live in the same config.json.
    setup = """
import os, sys
from freehand.cli import main
from freehand.runtime.auth import home
home().joinpath("config.json").write_text('{"shell_environment_policy":{"exclude":["CODEX_ACCESS_TOKEN"]}}')
"""
    if shared_notes:
        setup += """
from pathlib import Path
from freehand import session
session.set_trust(Path.cwd(), True)
"""
    return setup


def run(args, job, prepare=None):
    family, arm, task, trial = job
    root = args.out / f"{family}-{arm}-{task}-{trial}"
    root.mkdir(mode=0o700)
    work = root / "work"
    if prepare is None:
        prompt, starter, tests = TASKS[task]
        work.mkdir()
        files = starter if isinstance(starter, dict) else {"solution.py": starter}
        for path, source in files.items():
            (work / path).write_text(source)
        shared_notes = getattr(args, "shared_notes", False)
        if shared_notes or getattr(args, "project_notes", False):
            write_notes(work, shared_notes, RULES.get(task, ""))
        prompt += f"\nWork only in this directory. Use Python 3 standard library. Change only {', '.join(files)}. Verify your work. No network."

        def evaluate():
            return grade(work, files, tests, root / "grade")
    else:
        prompt, evaluate = prepare(task, work)
    shared_notes = getattr(args, "shared_notes", False)
    name, kind, model, url, rates = MODELS[family]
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
    if getattr(args, "rust", None):
        box += ["--ro-bind", args.rust, "/tmp/rust"]
        env["PATH"] = "/tmp/rust/bin:" + env["PATH"]
    secret = None
    if arm == "freehand":
        # FreeHand's own ChatGPT login is separate. Use its Responses provider
        # with only the current Codex bearer, never the refresh token or API key.
        if family != "gpt":
            raise ValueError("FreeHand only supports the GPT subscription arm")
        auth = json.loads((home / ".codex/auth.json").read_bytes())
        if auth.get("auth_mode") != "chatgpt" or not auth["tokens"].get("access_token"):
            raise ValueError("FreeHand requires an active ChatGPT Codex session")
        secret = auth["tokens"]["access_token"].encode()
        src = args.freehand / "src"
        box += ["--ro-bind", src.resolve(strict=True), "/tmp/freehand"]
        env["PYTHONPATH"] = "/tmp/freehand"
        if args.freehand_deps:
            box += ["--ro-bind", args.freehand_deps.resolve(strict=True), "/tmp/deps"]
            env["PYTHONPATH"] += ":/tmp/deps"
        # Receive the bearer after exec so it isn't in argv or /proc/*/environ.
        # The settings and session live only in the sandbox's tmpfs.
        cmd = [
            sys.executable,
            "-P",
            "-c",
            freehand_setup(shared_notes)
            + """
os.environ["CODEX_ACCESS_TOKEN"] = sys.stdin.read()
sys.exit(main())
""",
            "--provider",
            "openai-responses",
            "--api-base",
            url,
            "--api-key-env",
            "CODEX_ACCESS_TOKEN",
            "--model",
            model,
            "--effort",
            "low",
            "--json",
            "-p",
            prompt,
        ]
    elif arm == "codex":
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
        if getattr(args, "no_claude_md", False):
            env["CLAUDE_CODE_DISABLE_CLAUDE_MDS"] = "1"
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
        if arm == "direct":
            cmd.append("--no-completion-review")
    log = root / "events"
    start = time.monotonic()
    with log.open("wb") as out, (root / "err").open("wb") as err:
        proc = sp.Popen(
            box + cmd,
            cwd=work,
            env=env,
            stdin=sp.PIPE if secret else sp.DEVNULL,
            stdout=out,
            stderr=err,
            start_new_session=True,
        )
        try:
            proc.communicate(input=secret, timeout=args.timeout)
            rc = proc.returncode
        except sp.TimeoutExpired:
            os.killpg(proc.pid, signal.SIGKILL)
            proc.wait()
            rc = 124
    elapsed = round(time.monotonic() - start, 2)
    tokens, done = usage(log, arm)
    usd = (
        round(sum(x * y for x, y in zip(tokens, rates)) / 1e6, 6)
        if tokens and sum(tokens)
        else None
    )
    grade_passed, grade_seconds, grade_timed_out = evaluate()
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
        grade_passed=grade_passed,
        grade_seconds=grade_seconds,
        grade_timed_out=grade_timed_out,
        passed=grade_passed and done and rc == 0,
    )
    if tokens is None and arm not in ("codex", "freehand"):
        partial = partial_usage(log)
        if partial:
            row["partial_tokens"] = partial
            row["partial_usd"] = round(
                sum(x * y for x, y in zip(partial, rates)) / 1e6, 6
            )
    (root / "result.json").write_text(json.dumps(row))
    print(json.dumps(row), flush=True)


def job_blocks(args):
    """Shuffle before dispatch so worker timing cannot affect the schedule."""
    jobs = [
        (m, a, t, n)
        for m in args.models
        for a in args.arms
        if a not in ("codex", "freehand") or m == "gpt"
        for t in args.tasks
        for n in range(args.repeat)
    ]
    rng = random.Random(args.seed)
    if not args.paired:
        rng.shuffle(jobs)
        return [[job] for job in jobs]

    groups = {}
    for job in jobs:
        model, _, task, trial = job
        groups.setdefault((model, task, trial), []).append(job)
    blocks = list(groups.values())
    rng.shuffle(blocks)
    for block in blocks:
        rng.shuffle(block)
    return blocks


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("out", type=Path)
    p.add_argument("--stock", type=Path, required=True)
    p.add_argument("--candidate", type=Path, required=True)
    p.add_argument(
        "--freehand",
        type=Path,
        default=Path(".wizard/gauntlet/bar/freehand"),
        help="FreeHand repo root",
    )
    p.add_argument(
        "--freehand-deps", type=Path, help="Directory of FreeHand Python dependencies"
    )
    p.add_argument("--models", nargs="+", choices=MODELS, default=["gpt"])
    p.add_argument(
        "--arms",
        nargs="+",
        choices=ARMS,
        default=["stock", "control", "prompt", "meter", "tools", "both", "codex"],
    )
    p.add_argument(
        "--tasks", nargs="+", choices=TASKS, default=[t for t in BASE if t != "ledger"]
    )
    notes = p.add_mutually_exclusive_group()
    notes.add_argument(
        "--project-notes",
        action="store_true",
        help="Include a 47.8 KB CLAUDE.md made from public docs",
    )
    notes.add_argument(
        "--shared-notes",
        action="store_true",
        help="Include a 32 KiB AGENTS.md from the same docs and trust the temporary folder in FreeHand",
    )
    p.add_argument("--repeat", type=int, default=1)
    p.add_argument(
        "--paired",
        action="store_true",
        help="Shuffle model/task/trial blocks; each worker runs a block's arms in random order",
    )
    p.add_argument(
        "--seed", type=int, default=91, help="Job shuffle seed (default: 91)"
    )
    p.add_argument("--workers", type=int, default=2)
    p.add_argument("--timeout", type=int, default=180)
    p.add_argument(
        "--no-claude-md",
        action="store_true",
        help="Disable Wizard Claude instruction imports for the reference-only control",
    )
    args = p.parse_args()
    if set(args.tasks).intersection(RULES) and not args.shared_notes:
        p.error("rules tasks require --shared-notes")
    args.stock = args.stock.resolve(strict=True)
    args.candidate = args.candidate.resolve(strict=True)
    args.out = args.out.resolve()
    args.out.mkdir(mode=0o700)

    def run_block(block):
        for job in block:
            run(args, job)

    with ThreadPoolExecutor(args.workers) as pool:
        list(pool.map(run_block, job_blocks(args)))
