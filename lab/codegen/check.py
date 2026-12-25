"""Is src/agent/kernel.rs core.py again, and how fast is it?

    python3 lab/codegen/check.py [--fuzz N] [--seed N] [--under MICROSECONDS]

Builds the kernel with the little crate here, compares it with core.py on recorded and made-up logs, and times a run's
worth of steps. Exits 1 if anything differs, or if it takes longer than --under.
"""
import argparse
import json
import os
import random
import re
import shlex
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
sys.path.insert(0, str(ROOT / "lab"))

from lab import core, verify  # noqa: E402
from lab.store import LabError  # noqa: E402

KERNEL = ROOT / "src/agent/kernel.rs"
# It reads what a model and its commands wrote, so a mistake must not become a memory error, and it is a pure function.
BANNED = {"unsafe": r"\bunsafe\b", "IO, clocks, threads and processes": r"\bstd::(\{[^;]*\b)?(fs|io|net|env|process|thread|time|os)\b|\basm!",
          # It is a function of the log. The clock plays the same logs again, so what is kept between them would only fool it.
          "state outside State": r"\b(Mutex|RwLock|Atomic\w+|OnceLock|thread_local|mpsc)\b|\bstatic\s+mut\b",
          "crates other than anyhow and sha2": r"\bextern\s+crate\b|#\[link", "turning off the checks": r"#!?\[path|\bcfg!?\("}
FILES = {"../../lab/lab/default.json", "../../lab/lab/system.md"}


def rules(source: str):
    code = re.sub(r"\s*::\s*", "::", re.sub(r"//[^\n]*", "", source))
    for what, pattern in BANNED.items():
        if found := re.search(pattern, code):
            raise LabError(f"kernel.rs may not have {what}: `{found.group()}`")
    for name in re.findall(r"include(?:_str|_bytes)?!\s*\(([^)]*)\)", code):
        if name.strip().strip('"') not in FILES:
            raise LabError(f"kernel.rs may include only {' and '.join(sorted(FILES))}, not {name}")


def build(root: Path = ROOT) -> Path:
    crate = root / "lab/codegen"
    target = Path(os.environ.get("CODEGEN_TARGET") or crate / "target")
    done = subprocess.run(["cargo", "build", "--release", "--locked", "--quiet", "--manifest-path", str(crate / "Cargo.toml"), "--target-dir", str(target)],
                          stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    if done.returncode:
        raise LabError(f"it does not build:\n{done.stdout[-6000:]}")
    return target / "release/kernel"


def same(binary: Path, fuzz: int, seed: int):
    fixture = ROOT / "tests/fixtures/kernel.jsonl"
    cases = [json.loads(line) for line in fixture.read_text(encoding="utf-8").splitlines()]
    logs = [(case["name"], {k: case[k] for k in ("spec", "model")} | {"dir": case.get("dir", "/work"), "log": case.get("log", [])}) for case in cases]
    logs += [("a long run", long_run(random.Random(seed), 60))]
    with subprocess.Popen([str(binary)], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as proc:
        for name, case in logs:
            proc.stdin.write(json.dumps(case, ensure_ascii=False) + "\n")
            proc.stdin.flush()
            if not (line := proc.stdout.readline()):
                raise LabError(f"it died on {name}")
            verify.compare(name, case, json.loads(line))
        proc.stdin.close()
    # --fuzz and the recorded runs of this machine
    verify.main(argparse.Namespace(core=shlex.quote(str(binary)), ids=[], fuzz=fuzz, seed=seed))


SNIPPETS = ["def mean(xs):\n    return sum(xs) / len(xs)\n", "error[E0308]: mismatched types\n  --> src/lib.rs:41:9\n", "ok   \t0.412s\n", "    \"name\": \"wizard\",\n",
            "test parser::tests::reads_a_float ... ok\n", "drwxr-xr-x 2 nobody users 4096 Dec 25 11:40 .\n", "+    let mut out = String::new();\n", "warnings: 0 · façade ✓\n",
            "\x1b[32mpassed\x1b[0m 118 tests in 3.2s\n", "C:\\Users\\x\\repo> dir\n"]


def long_run(rng, steps: int, spec=None) -> dict:
    """A log like a real run's: replies with a call or two, and results from a line to a few pages."""
    spec = spec or {}
    case = {"spec": spec, "model": "claude-sonnet-5-6", "dir": "/work"}
    log, state = [], core.State(core.lower(spec, case["model"]), case, [])
    prompt = 3000

    def add(event):
        log.append(event)
        state.add(event)

    def page(most):
        return "".join(rng.choices(SNIPPETS, k=int(most ** rng.random())))
    add({"kind": "user", "text": "Fix the failing test in tests/test_stats.py. " + page(20)})
    while state.step < steps:
        todo = state.next()
        if todo["do"] == "exec":
            for call in todo["calls"]:
                text = page(300)
                prompt += len(text) // 4
                add({"kind": "result", "id": call["id"], "text": text, "exit": rng.choice([0, 0, 0, 1]), "secs": round(rng.random(), 3)})
        elif todo["do"] == "rewrite":
            prompt = max(prompt - todo["event"]["saved"], 3000)
            add(todo["event"])
        else:
            assert todo["do"] == "sample", todo
            n = state.step + 1
            add({"kind": "sample", "step": n, "sha": "0" * 64, "snap": None, "at": 1.5 * n})
            uses = [{"type": "tool_use", "id": f"toolu_{n:04}_{i}", "function": {"name": "bash", "arguments": {"command": f"sed -n '{n},{n + 40}p' src/lib.rs", "timeout": 60}}}
                    for i in range(rng.choice([1, 1, 1, 2, 3]))]
            content = [{"type": "thinking", "thinking": page(8), "signature": "c2ln" * 60}, {"type": "text", "text": page(3) or "Looking."}, *uses]
            add({"kind": "reply", "message": {"role": "assistant", "content": content}, "stop": "tool_use", "model": case["model"], "provider": "claude-code",
                 "usage": {"prompt": prompt, "cache_read": prompt - 500, "cache_write": 500, "output": 300, "reasoning": 100}, "usd": 0.0123, "window": 200000, "secs": 3.25})
    return {**case, "log": log}


def workload(seed: int) -> str:
    """One long run, one that drops old output as it goes, and many short ones."""
    rng = random.Random(seed)
    runs = [long_run(rng, 400, {"shrink_at": 0}), long_run(rng, 200, {"shrink_at": 60000, "shrink_keep": 6}), *(long_run(rng, 8) for _ in range(40))]
    return "".join(json.dumps(case, ensure_ascii=False) + "\n" for case in runs)


def speed(binary: Path, seed: int) -> tuple:
    """Steps in the workload, and microseconds for all of them."""
    out = subprocess.run([str(binary), "speed"], input=workload(seed), stdout=subprocess.PIPE, text=True, check=True).stdout.split()
    return int(out[0]), float(out[1])


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--fuzz", type=int, default=2000, metavar="N", help="made-up logs to compare (2000)")
    parser.add_argument("--seed", type=int, default=0, help="for the made-up logs and the timed ones")
    parser.add_argument("--under", type=float, metavar="US", help="fail if the timed logs take longer, in microseconds")
    args = parser.parse_args()
    try:
        rules(KERNEL.read_text(encoding="utf-8"))
        binary = build()
        same(binary, args.fuzz, args.seed)
        steps, micros = speed(binary, args.seed)
    except (LabError, core.BadHarness) as error:
        print(f"wrong: {error}", file=sys.stderr)
        return 1
    print(f"{micros:.0f} microseconds for {steps} events, {micros / steps:.2f} each")
    if args.under and micros > args.under:
        print(f"too slow: it has to take under {args.under:.0f}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
