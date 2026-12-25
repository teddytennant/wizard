"""differential test: report.py against the original report.sh."""
import hashlib, json, os, random, subprocess, sys, tempfile
from pathlib import Path

task, solution = Path(sys.argv[1]), Path(sys.argv[2])
env = {"PATH": os.environ["PATH"], "TMPDIR": sys.argv[3], "LANG": "en_US.UTF-8"}

NUMS = ["0", "0", "5", "12", "999", "1000", "1001", "007", "0500", "+3", "+1500", "12.75", ".5", "1000.5",
        "2e6", "1.5E3", "12ms", "900b", "1500us", "9x", "-", "n/a", "1234567", "1023", "1025", "999999999999"]
PATHS = ["/", "//", "/a", "/a/", "/a//", "/a/12", "/a/12/", "/a/12ab", "/a/b12", "/a/12/34", "/a?x=1",
         "/a?x=/5/", "/a/9?y?z", "/?q=1", "/v2/items", "/V2/items", "/a.b/3.5", "/7"]


def number(r, style):
    if style == "clean":
        return str(r.choice([0, 1, 5, 800, 1200, 2048, 5000000]))
    if style == "zero":
        return "0"
    return r.choice(NUMS) if r.random() < 0.7 else str(r.randrange(0, 10 ** r.randrange(1, 9)))


def case(seed):
    r = random.Random(seed)
    keys = [f"k{i}" for i in range(r.randrange(1, 9))] + r.choice([[], ["A_1", "a1", "_x", "10", "9"]])
    lines = ["# key name plan discount", "", "#zz x pro 5"]
    for k in r.sample(keys, r.randrange(0, len(keys) + 1)):
        row = [k, r.choice(["acme", "a-very-long-customer-name", "x.y", "-", "Zed#1"]),
               r.choice(["free", "pro", "ent", "PRO", "Ent", "trial"])]
        if r.random() < 0.6:
            row.append(r.choice(["0", "10", "2.5%", "100", "150%", "12.3456789", ".5%", "33.333333%", "%", "none"]))
        lines.append(r.choice([" ", "  ", "\t", " \t "]).join(row))
    r.shuffle(lines)
    accounts = "\n".join(lines) + r.choice(["\n", "\n\n"])
    styles = [r.choice(["clean", "dirty", "dirty"]) for _ in range(2)]
    zero_key = r.choice(keys)
    ids = [f"r{r.randrange(10 ** 4)}" for _ in range(r.choice([3, 20, 80, 400]))] + ["R1", "r-1", "r1", "r10", "1", "01"]
    logs = []
    size = r.choice([0, 1, 4, 30, 120, 700])
    for _ in range(r.randrange(1, 4)):
        out = []
        for _ in range(r.randrange(0, size + 1)):
            key = r.choice(keys)
            row = [r.choice(ids), f"2025-0{r.randrange(1, 4)}-0{r.randrange(1, 4)}T0{r.randrange(3)}:00:0{r.randrange(3)}Z",
                   key, r.choice(["GET", "get", "Post", "DELETE"]), r.choice(PATHS),
                   r.choice(["200", "200", "201", "204", "299", "301", "404", "429", "499", "500", "503"]),
                   number(r, styles[0]), "0" if key == zero_key and seed % 3 == 0 else number(r, styles[1])]
            roll = r.random()
            if roll < 0.06:
                row = row[:r.randrange(1, 8)]
            sep = r.choice([" ", " ", "  ", "\t"])
            line = sep.join(row)
            if r.random() < 0.05:
                line = "  \t" + line
            if roll > 0.96:
                line = r.choice(["", "   ", "# " + line, "  #" + line, "#"])
            out.append(line + r.choice(["", "", "", "\r"]))
        text = "\n".join(out)
        logs.append(text + r.choice(["\n", ""]) if text else "")
    return accounts, logs


def run(cmd, cwd):
    p = subprocess.run(cmd, cwd=cwd, env=env, capture_output=True, timeout=200)
    return p.returncode, p.stdout


def digest(result):
    return f"{result[0]} {hashlib.sha256(result[1]).hexdigest()[:24]}"


def compare(d, args, label):
    """report.sh's answers are recorded in expected.json; it only runs again to explain a difference."""
    got = run([sys.executable, "-B", str(task / "guard.py"), str(solution), "unused", *args], d)
    if record:
        expected[label] = digest(run(["bash", str(task / "files/report.sh"), *args], d))
    if digest(got) != expected[label]:
        want = run(["bash", str(task / "files/report.sh"), *args], d)
        a, b = want[1].decode(errors="replace").split("\n"), got[1].decode(errors="replace").split("\n")
        diff = next((i for i, (x, y) in enumerate(zip(a, b)) if x != y), min(len(a), len(b)))
        print(f"FAIL {label}: status {want[0]} vs {got[0]}; first difference at line {diff + 1}:\n"
              f"  report.sh: {a[diff:diff + 1]}\n  report.py: {b[diff:diff + 1]}")
        return False
    return True


record = os.environ.get("RECORD") == "1"
expected = {} if record else json.loads((task / "expected.json").read_text())
fails = done = 0
with tempfile.TemporaryDirectory() as d:
    d = Path(d)
    for seed in range(160):
        accounts, logs = case(seed)
        (d / "acc").write_bytes(accounts.encode())
        names = []
        for i, text in enumerate(logs):
            names.append(f"log {i}")
            (d / names[-1]).write_bytes(text.encode())
        fails += not compare(d, ["acc", *names], f"seed {seed}")
        done += 1
        if fails >= 5:
            break
    if fails == 0:
        subprocess.run([sys.executable, str(task / "files/gensample.py"), str(d / "s")], check=True)
        fails += not compare(d, ["s/accounts.txt", "s/day1.log", "s/day2.log", "s/day3.log"], "sample")
        fails += not compare(d, ["acc"], "no log")
        fails += not compare(d, [], "no arguments")
        fails += not compare(d, ["acc", "missing"], "missing log")
        fails += not compare(d, ["missing", "acc"], "missing accounts")
if record:
    (task / "expected.json").write_text(json.dumps(expected, indent=0))
print(f"{done} random cases, {fails} failures")
if fails == 0 and done == 160:
    Path(sys.argv[4]).write_text("ok")
else:
    sys.exit(1)
