import glob
import os
import resource
import subprocess
import sys

here = os.environ["HIDDEN"]


def run(exe, path, nursery, heap, timeout=200):
    env = dict(os.environ, LISP_NURSERY=str(nursery), LISP_HEAP=str(heap), ASAN_OPTIONS="detect_leaks=0")
    return subprocess.run([exe, path], env=env, capture_output=True, timeout=timeout)


def fail(msg):
    print("FAIL:", msg)
    sys.exit(1)


for path in sorted(glob.glob(os.path.join(here, "*.lisp"))):
    want = open(path[:-5] + ".out", "rb").read()
    name = os.path.basename(path)
    for nursery in (1, 2, 3, 5, 8, 13, 40, 200, 4096):
        for heap in (1, 50, 65536):
            r = run("./asan", path, nursery, heap)
            if r.returncode or r.stdout != want:
                fail(f"{name} with LISP_NURSERY={nursery} LISP_HEAP={heap}: exit {r.returncode}\n"
                     f"stdout: {r.stdout[:300]!r}\nwant:   {want[:300]!r}\nstderr: {r.stderr[:600]!r}")

# minor collections must not get more expensive as old objects pile up
src = open(os.path.join(here, "perf.lisp.in")).read()
times = {}


def spent():
    """CPU seconds of the programs run so far, so that a busy machine is no excuse and no trouble."""
    used = resource.getrusage(resource.RUSAGE_CHILDREN)
    return used.ru_utime + used.ru_stime


for size in (10, 200000):
    open(f"perf{size}.lisp", "w").write(src.replace("SIZE", str(size)))
    start = spent()
    r = run("./lisp", f"perf{size}.lisp", 2000, 2000000)
    times[size] = spent() - start
    if r.returncode or r.stdout.strip() != str(size).encode():
        fail(f"perf program: exit {r.returncode} {r.stdout[:200]!r} {r.stderr[:400]!r}")
if times[200000] > times[10] * 3 + 0.6:
    fail(f"churning takes {times[200000]:.2f}s with 200000 old objects alive and {times[10]:.2f}s without them")

open(os.environ["MARK"], "w").write("done")
print("ok")
