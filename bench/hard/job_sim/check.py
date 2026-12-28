import os, sys, shutil, subprocess, tempfile, json
sys.path.insert(0, os.environ["TASK"])
sys.dont_write_bytecode = True
import perf, gen

TASK = os.environ["TASK"]


def snapshot(src, dst):
    """Copy only the package's Python files, so nothing else in the tree counts."""
    pkg = os.path.join(dst, "jobsim")
    os.makedirs(pkg)
    for f in os.listdir(os.path.join(src, "jobsim")):
        if f.endswith(".py"):
            shutil.copy(os.path.join(src, "jobsim", f), pkg)


def main():
    tmp = tempfile.mkdtemp()
    try:
        mine, orig = os.path.join(tmp, "mine"), os.path.join(tmp, "orig")
        snapshot(os.getcwd(), mine)
        snapshot(os.path.join(TASK, "files"), orig)
        cmd = [sys.executable, "-B", "-m", "jobsim"]
        for seed in range(600):
            data = gen.small(seed)
            _, _, want = perf.run(cmd, data, 10, cwd=orig)
            _, rc, got = perf.run(cmd, data, 10, cwd=mine)
            if rc != 0 or got != want:
                a, b = got.splitlines(), want.splitlines()
                i = next((i for i in range(min(len(a), len(b))) if a[i] != b[i]), min(len(a), len(b)))
                perf.fail(f"output differs from the original (stream {seed}, rc {rc}, output line {i + 1}: {a[i:i+1]} != {b[i:i+1]})")
        expected = json.load(open(os.path.join(TASK, "expected.json")))
        for name in gen.BIG:
            # the yardstick is timed again beside each workload, as load changes
            limit = max(6.0, 50 * perf.calibrate())
            cpu, rc, got = perf.run(cmd, gen.big(name), limit * 2 + 1, cwd=mine)
            print(f"{name}: {cpu:.2f}s cpu (limit {limit:.2f}s)")
            if rc is None or cpu > limit:
                perf.fail(f"workload {name} too slow")
            if rc != 0 or perf.digest(got) != expected[name]:
                perf.fail(f"workload {name}: wrong output (rc {rc})")
        print("PASS")
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


main()
