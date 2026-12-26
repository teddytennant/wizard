"""Is src/agent/kernel.rs core.py again, and how fast is it?

    python3 lab/codegen/check.py [--fuzz N] [--seed N] [--under MICROSECONDS]

Builds the kernel with the little crate here, compares it with core.py on recorded and made-up logs, among them those it is
then timed on and one more than twice as long. Exits 1 if anything differs, or if it takes longer than --under.
"""
import argparse
import hashlib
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
FILES = {"../../lab/lab/default.json", "../../lab/lab/system.md"}
# What the kernel may use of what could do more than compute: anything else has to be added here first. It is a function of the
# log, so no IO, and no state outside `State`: the clock plays the same logs again, and what is kept between them would only fool
# it. That there is no `unsafe` rustc sees to, with `forbid(unsafe_code)` on the module here and in Wizard.
CRATES = {"anyhow", "sha2"}
MODULES = {"array", "ascii", "borrow", "boxed", "cell", "char", "cmp", "collections", "convert", "default", "error", "f64", "fmt", "hash", "hint", "iter", "marker",
           "mem", "num", "ops", "option", "rc", "result", "simd", "slice", "str", "string", "sync", "vec", *(f"{sign}{bits}" for sign in "iu" for bits in (8, 16, 32, 64, 128, "size"))}
MACROS = {"anyhow", "assert", "assert_eq", "assert_ne", "bail", "concat", "debug_assert", "debug_assert_eq", "debug_assert_ne", "ensure", "format", "include_str",
          "macro_rules", "matches", "panic", "stringify", "todo", "unimplemented", "unreachable", "vec", "write", "writeln"}
ATTRIBUTES = {"allow", "cold", "default", "derive", "expect", "inline", "must_use", "repr", "rustfmt", "track_caller"}
STATE = r"\b(static\s+mut|LazyLock\s+as|thread_local|Mutex|RwLock|Condvar|Barrier|Once\w*|Atomic\w*|atomic|mpsc|mpmc|Arc|Weak|leak)\b"
TOKEN = re.compile(r"""//[^\n]* | /\* | b?r(\#*)".*?"\1 | b?"(?:\\.|[^"\\])*" | b?'(?:\\[^']+|\\'|[^'\\])' """, re.S | re.X)


def bare(source: str) -> str:
    """Rust without its comments, and with nothing in its strings but for what `include_str!` is given."""
    out, at = [], 0
    while found := TOKEN.search(source, at):
        out.append(source[at:found.start()])
        at, token = found.end(), found.group()
        if token == "/*":
            depth = 1
            while depth and (mark := re.compile(r"/\*|\*/").search(source, at)):
                depth, at = depth + (1 if mark.group() == "/*" else -1), mark.end()
            token = " "
        elif token.startswith("//"):
            token = " "
        elif not re.search(r"\binclude_str\s*!\s*[(\[{]\s*$", "".join(out[-3:])):
            token = "0"  # a value, as good as any
        out.append(token)
    return re.sub(r"\s*::\s*", "::", re.sub(r"\s+", " ", "".join(out) + source[at:])).replace("r#", "")


def uses(tree: str) -> list:
    """The first name of each path in what follows `std::`: `a::b` or `{a::b, c::{d, e}}`."""
    if not tree.startswith("{"):
        return [re.match(r"\w*", tree).group()]
    out, depth, start = [], 0, 1
    for i, c in enumerate(tree):
        depth += (c == "{") - (c == "}")
        if depth == 1 and c == "," or not depth:
            out += [re.match(r"\s*(\w*)", tree[start:i]).group(1)] if tree[start:i].strip() else []
            start = i + 1
        if not depth:
            return out
    return out


def rules(source: str):
    code = bare(source)

    def refuse(what, found):
        raise LabError(f"kernel.rs may not have {what}: `{found}`")
    if found := re.search(STATE, code):
        refuse("state outside State", found.group())
    if found := re.search(r"\bextern\b|\basm\b|\bmod\b", code):
        refuse("other code than its own", found.group())
    # Whether a `LazyLock` was used yet is state too, so there is one way to have one: as a constant that is only read.
    lazy = r"\buse std::sync::LazyLock ?;|\bstatic (\w+) ?: ?LazyLock ?<[^=;]*> ?= ?LazyLock::new ?\("
    if found := re.search(r".{0,30}\bLazyLock\b.{0,30}", re.sub(lazy, "", code)):
        refuse("a LazyLock that is more than a `static NAME: LazyLock<T> = LazyLock::new(...)`", found.group())
    if found := re.search(r"\b(crate|super)\b(::\w+)?", code):
        refuse("other code than its own", found.group())
    for found in re.finditer(r"\b(std|core|alloc)\b(::)?", code):
        names = uses(code[found.end():]) if found[2] else [""]
        if wrong := [name for name in names if name not in MODULES]:
            refuse("more of the standard library than MODULES in check.py", f"{found[1]}::{wrong[0]}")
    for found in re.finditer(r"\buse (?:::)?(\w+)", code):  # what is not std is a crate, or a name of its own
        if found[1] not in {"std", "core", "alloc", "self", *CRATES} and not re.search(rf"\b(enum|struct|trait) {found[1]}\b", code):
            refuse("crates other than " + " and ".join(sorted(CRATES)), found.group())
    own = set(re.findall(r"\bmacro_rules ?! ?(\w+)", code))
    for found in re.finditer(r"\b(\w+) ?! ?[(\[{]", code):
        if found[1] not in MACROS | own | {"if", "while", "match", "return", "in"}:
            refuse("macros other than MACROS in check.py", f"{found[1]}!")
    for found in re.finditer(r"#!? ?\[ ?(\w+)", code):
        if found[1] not in ATTRIBUTES:
            refuse("attributes other than ATTRIBUTES in check.py", found.group())
    for found in re.finditer(r"\binclude_str ?! ?[(\[{]([^)\]}]*)", code):
        if found[1].strip().strip('"') not in FILES:
            raise LabError(f"kernel.rs may include only {' and '.join(sorted(FILES))}, not {found[1]}")


def build(root: Path = ROOT) -> Path:
    crate = root / "lab/codegen"
    target = Path(os.environ.get("CODEGEN_TARGET") or crate / "target")
    done = subprocess.run(["cargo", "build", "--release", "--locked", "--quiet", "--manifest-path", str(crate / "Cargo.toml"), "--target-dir", str(target)],
                          stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    if done.returncode:
        raise LabError(f"it does not build:\n{done.stdout[-6000:]}")
    return target / "release/kernel"


def asked(case: dict) -> dict:
    """What else Wizard has the kernel do: write the log, name the harness, list its tools. The clock is on the first of those too."""
    log, harness = case["log"], core.lower(case["spec"], case["model"])
    state = core.State(harness, case, log)
    return {"log": [core.canonical(event) for event in log], "sha": [core.sha(event) for event in log],
            "strip": [event["text"].strip() for event in log if isinstance(event.get("text"), str)],
            "plain": core.canonical(core.plain(harness)), "tools": core.canonical(core.tools(harness)), "droppable": core.canonical(state.droppable()),
            "answered": [str(event["id"] in state.where).lower() for event in log if isinstance(event.get("id"), str)], "unanswered": True}


def rest(name: str, case: dict, answer: dict):
    if "error" in answer:
        return
    for what, right in asked(case).items():
        if (got := answer.get("rest", {}).get(what)) == right:
            continue
        says, of = f"`{'canonical' if what == 'log' else what}` differs", ""
        if isinstance(right, list) and isinstance(got, list) and len(got) == len(right):
            n = next(n for n, (a, b) in enumerate(zip(right, got)) if a != b)
            of, right, got = f" for event {n}", right[n], got[n]
        raise LabError(f"{name}: {says}{of}\n  here  {str(right)[:300]}\n  there {str(got)[:300]}")


def same(binary: Path, fuzz: int, seed: int):
    fixture = ROOT / "tests/fixtures/kernel.jsonl"
    cases = [json.loads(line) for line in fixture.read_text(encoding="utf-8").splitlines()]
    logs = [(case["name"], {k: case[k] for k in ("spec", "model")} | {"dir": case.get("dir", "/work"), "log": case.get("log", [])}) for case in cases]
    rng = random.Random(seed)
    logs += [(f"timed log {n}", json.loads(line)) for n, line in enumerate(workload(seed).splitlines())]
    logs += [("a long run", long_run(rng, 60)), ("a very long one", long_run(rng, rng.randrange(800, 1200), {"shrink_at": rng.choice([0, 20000])}, 2))]
    with subprocess.Popen([str(binary)], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as proc:
        for name, case in logs:
            proc.stdin.write(json.dumps(case, ensure_ascii=False) + "\n")
            proc.stdin.flush()
            if not (line := proc.stdout.readline()):
                raise LabError(f"it died on {name}")
            answer = json.loads(line)
            verify.compare(name, case, answer)
            rest(name, case, answer)
        proc.stdin.close()
    # --fuzz and the recorded runs of this machine
    verify.main(argparse.Namespace(core=shlex.quote(str(binary)), ids=[], fuzz=fuzz, seed=seed), rest)


SNIPPETS = ["def mean(xs):\n    return sum(xs) / len(xs)\n", "error[E0308]: mismatched types\n  --> src/lib.rs:41:9\n", "ok   \t0.412s\n", "    \"name\": \"wizard\",\n",
            "test parser::tests::reads_a_float ... ok\n", "drwxr-xr-x 2 nobody users 4096 Dec 25 11:40 .\n", "+    let mut out = String::new();\n", "warnings: 0 · façade ✓\n",
            "\x1b[32mpassed\x1b[0m 118 tests in 3.2s\n", "C:\\Users\\x\\repo> dir\n"]


def long_run(rng, steps: int, spec=None, pages=300) -> dict:
    """A log like a real run's: replies with a call or two, and results from a line to a few pages (`pages` lines)."""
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
                text = page(pages)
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
    """Steps in the workload, and microseconds for all of them. What the clock is on is asked in the same order before it starts, in a
    process that was asked nothing else, and again after: all it said has to be what core.py says."""
    cases = workload(seed)
    steps, micros, *said = subprocess.run([str(binary), "speed"], input=cases, stdout=subprocess.PIPE, text=True, check=True).stdout.split()
    right = hashlib.sha256()
    for line in cases.splitlines():
        case = json.loads(line)
        state = core.State(core.lower(case["spec"], case["model"]), case, [])
        for event in case["log"]:
            right.update(core.canonical(event).encode())
            state.add(event)
            action = state.next()
            if action["do"] == "sample":
                right.update(core.sha(action["request"]).encode() + core.canonical(action["request"]["messages"]).encode())
    if said != [right.hexdigest()] * 2:
        raise LabError("asked only what the clock asks, it says something else than core.py")
    return int(steps), float(micros)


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
