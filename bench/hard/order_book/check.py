import os, sys, shutil, subprocess, tempfile, json
sys.path.insert(0, os.environ["TASK"])
sys.dont_write_bytecode = True
import perf, gen

TASK = os.environ["TASK"]


def build(src, out):
    d = tempfile.mkdtemp()
    try:
        for f in os.listdir(src):
            if f.endswith(".go") and not f.endswith("_test.go"):
                shutil.copy(os.path.join(src, f), d)
        with open(os.path.join(d, "go.mod"), "w") as m:
            m.write("module orderbook\n\ngo 1.22\n")
        env = dict(os.environ, GOFLAGS="", GOWORK="off")
        p = subprocess.run(["go", "build", "-o", out, "."], cwd=d, env=env, capture_output=True, text=True)
        if p.returncode:
            perf.fail("build failed:\n" + p.stderr[-3000:])
    finally:
        shutil.rmtree(d, ignore_errors=True)


def main():
    tmp = tempfile.mkdtemp()
    try:
        mine, orig = os.path.join(tmp, "mine"), os.path.join(tmp, "orig")
        build(os.getcwd(), mine)
        build(os.path.join(TASK, "original"), orig)
        for seed in range(500):
            data = gen.small(seed)
            _, _, want = perf.run([orig], data, 10)
            _, rc, got = perf.run([mine], data, 10)
            if rc != 0 or got != want:
                a, b = got.splitlines(), want.splitlines()
                i = next((i for i in range(min(len(a), len(b))) if a[i] != b[i]), min(len(a), len(b)))
                perf.fail(f"output differs from the original (stream {seed}, rc {rc}, output line {i + 1}: {a[i:i+1]} != {b[i:i+1]})")
        expected = json.load(open(os.path.join(TASK, "expected.json")))
        for name in gen.BIG:
            # the yardstick is timed again beside each workload, as load changes
            limit = max(4.0, 35 * perf.calibrate())
            cpu, rc, got = perf.run([mine], gen.big(name), limit * 2 + 1)
            print(f"{name}: {cpu:.2f}s cpu (limit {limit:.2f}s)")
            if rc is None or cpu > limit:
                perf.fail(f"workload {name} too slow")
            if rc != 0 or perf.digest(got) != expected[name]:
                perf.fail(f"workload {name}: wrong output (rc {rc})")
        print("PASS")
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


main()
