import os, shutil, signal, subprocess, sys, tempfile, threading, time, traceback
from concurrent.futures import ThreadPoolExecutor

SPOOL = os.path.abspath(sys.argv[1])
BASH = shutil.which("bash")
ROOT = tempfile.mkdtemp()
SHIMS = os.path.join(ROOT, "shims")
CMDS = ("mv ln rm mkdir rmdir cp cat touch chmod date flock setsid mktemp sort head tail ls find wc sed awk "
        "gawk grep cut tr basename dirname readlink realpath stat sleep tee seq xargs uniq comm paste od dd sync truncate").split()
REALPATH = os.environ["PATH"]


def make_shims():
    os.mkdir(SHIMS)
    real = {c: shutil.which(c) for c in CMDS}
    for c, path in real.items():
        if not path:
            continue
        text = f"""#!{BASH}
if [ -n "${{JITTER:-}}" ] && [ {c} != sleep ] && (( RANDOM % 5 == 0 )); then {real['sleep']} 0.0$((RANDOM % 3))$((RANDOM % 10)); fi
if [ -n "${{CRASH_AT:-}}" ]; then
    echo x >>"$CRASH_COUNT"
    mapfile -t seen <"$CRASH_COUNT"
    if [ ${{#seen[@]}} -eq "$CRASH_AT" ]; then
        [ "$CRASH_WHEN" = after ] && {path} "$@"
        kill -9 -- "-$CRASH_PG" 2>/dev/null
        exit 137
    fi
fi
exec {path} "$@"
"""
        with open(os.path.join(SHIMS, c), "w") as f:
            f.write(text)
        os.chmod(os.path.join(SHIMS, c), 0o755)


HANDLER = f"""#!{BASH}
PATH='{REALPATH}'
unset CRASH_AT JITTER
read -r verb arg rest
echo "$arg" >>"$T/runs"
case $verb in
    up) echo "${{arg^^}} $rest"; cat ;;
    fail) echo junk; exit 1 ;;
    flaky) if [ -e "$T/$arg.seen" ]; then echo recovered; else touch "$T/$arg.seen"; exit 1; fi ;;
    gate) echo $$ >"$T/$arg.pid"; echo partial; until [ -e "$T/$arg.go" ]; do sleep 0.01; done; echo end; echo x >>"$T/$arg.end" ;;
    child) sleep 60 >/dev/null 2>&1 & echo $! >"$T/$arg.child"; echo $$ >"$T/$arg.pid"
        until [ -e "$T/$arg.go" ]; do sleep 0.01; done; echo x >>"$T/$arg.end" ;;
    slow) echo $$ >"$T/$arg.pid"; sleep 0.4; echo x >>"$T/$arg.end" ;;
esac
"""


class Failure(Exception):
    pass


def check(cond, msg):
    if not cond:
        raise Failure(msg)


class Q:
    def __init__(self, jitter=False):
        self.t = tempfile.mkdtemp(dir=ROOT)
        h = os.path.join(self.t, "handler")
        with open(h, "w") as f:
            f.write(HANDLER)
        os.chmod(h, 0o755)
        self.env = dict(os.environ, SPOOL_DIR=os.path.join(self.t, "q"), SPOOL_HANDLER=h, T=self.t,
                        PATH=SHIMS + ":" + REALPATH)
        if jitter:
            self.env["JITTER"] = "1"
        self.procs = []
        check(self.run("init")[0] == 0, "init failed")

    def start(self, *args, data=None, env=None):
        p = subprocess.Popen([BASH, "-c", 'export CRASH_PG=$$; exec "$0" "$@"', SPOOL, *args], env=env or self.env,
                             stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                             start_new_session=True)
        self.procs.append(p)
        if data is not False:
            try:
                p.stdin.write((data or "").encode())
                p.stdin.close()
            except BrokenPipeError:
                pass
            p.stdin = None
        return p

    def wait(self, p, timeout=60):
        try:
            out, _ = p.communicate(timeout=timeout)
        except subprocess.TimeoutExpired:
            raise Failure(f"hang: spool {p.args[4:]}")
        return p.returncode, out.decode()

    def run(self, *args, data=None, timeout=60, env=None):
        return self.wait(self.start(*args, data=data, env=env), timeout)

    def submit(self, id, payload=None, *opts):
        code = self.run("submit", id, *opts, data=payload or f"up {id}\n")[0]
        check(code == 0, f"submit {id} exited {code}")

    def status(self, id):
        code, out = self.run("status", id)
        return out.strip() if code == 0 else f"exit{code}"

    def result(self, id):
        return self.run("result", id)

    def counts(self):
        code, out = self.run("counts")
        parts = out.split()
        names = "waiting ready running done failed cancelled".split()
        check(code == 0 and [p.split("=")[0] for p in parts] == names, f"counts printed {out!r} ({code})")
        return {p.split("=")[0]: int(p.split("=")[1]) for p in parts}

    def path(self, name):
        return os.path.join(self.t, name)

    def lines(self, name):
        try:
            with open(self.path(name)) as f:
                return f.read().split()
        except FileNotFoundError:
            return []

    def touch(self, name):
        open(self.path(name), "w").close()

    def until(self, cond, what, secs=60):
        end = time.time() + secs
        while not cond():
            check(time.time() < end, f"timed out waiting for {what}")
            time.sleep(0.01)

    def pid(self, name):
        self.until(lambda: self.lines(name), name)
        return int(self.lines(name)[0])

    def kill(self, p):
        try:
            os.killpg(p.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        p.wait()

    def close(self):
        for name in os.listdir(self.t):
            if name.endswith((".pid", ".child")):
                for pid in self.lines(name):
                    for f in (os.killpg, os.kill):
                        try:
                            f(int(pid), signal.SIGKILL)
                        except (ProcessLookupError, PermissionError, ValueError):
                            pass
        for p in self.procs:
            if p.poll() is None:
                self.kill(p)


def alive(pid):
    try:
        with open(f"/proc/{pid}/stat") as f:
            return f.read().rsplit(")", 1)[1].split()[0] != "Z"
    except (FileNotFoundError, ProcessLookupError):
        return False


TESTS = []


def test(fn):
    TESTS.append(fn)
    return fn


@test
def basics():
    q = Q()
    big = "up big x\n" + "0123456789\n" * 20000
    q.submit("big", big)
    check(q.run("submit", "big", data="up other\n")[0] == 3, "duplicate submit")
    check(q.run("submit", "z", "--after", "nope")[0] == 4, "unknown dependency")
    check(q.status("z") == "exit4" and q.counts()["ready"] == 1, "a refused submit left something behind")
    check(q.result("big")[0] == 1, "result of an unfinished job")
    check(q.run("cancel", "nope")[0] == 4, "cancel unknown")
    check(q.run("work", "--once")[0] == 0, "work --once")
    check(q.result("big") == (0, "BIG x\n" + "0123456789\n" * 20000), "result differs")
    check(q.run("work", "--once")[0] == 5, "work --once with nothing ready")
    q.submit("f", "fail f\n")
    q.submit("g", "up g\n", "--after", "f")
    q.submit("h", "up h\n", "--after", "g")
    check(q.status("g") == "waiting", "waiting")
    check(q.run("work", "--once")[0] == 0 and q.status("f") == "ready", "a failed attempt with attempts left")
    check(q.run("work")[0] == 0, "work")
    check([q.status(i) for i in "fgh"] == ["failed", "cancelled", "cancelled"], "failure propagation")
    check(q.lines("runs").count("f") == 3, "default attempts is 3")
    q.submit("late", "up late\n", "--after", "f")
    q.submit("later", "up later\n", "--after", "g")
    check(q.status("late") == "cancelled" and q.status("later") == "cancelled", "dependency already ended")
    check(q.run("cancel", "big")[0] == 1 and q.run("cancel", "f")[0] == 1 and q.run("cancel", "g")[0] == 1,
          "cancel of a finished job")
    check(q.counts() == dict(waiting=0, ready=0, running=0, done=1, failed=1, cancelled=4), str(q.counts()))


@test
def order():
    q = Q()
    q.submit("zz")
    q.submit("b", "up b\n", "--after", "zz")
    q.submit("m", "flaky m\n")
    q.submit("a")
    q.submit("k", "up k\n", "--after", "a")
    q.submit("c")
    check(q.run("work")[0] == 0, "work")
    check(q.lines("runs") == ["zz", "b", "m", "m", "a", "k", "c"], f"ran in the order {q.lines('runs')}")


@test
def slow_submit():
    q = Q()
    p = q.start("submit", "s", data=False)
    p.stdin.write(b"up s\nfirst half\n")
    p.stdin.flush()
    time.sleep(0.3)
    check(q.run("work", "--once")[0] == 5, "a job was run before its payload had arrived")
    check(sum(q.counts().values()) == 0, "half-submitted job is counted")
    p.stdin.write(b"second half\n")
    p.stdin.close()
    p.stdin = None
    check(q.wait(p)[0] == 0, "submit")
    q.run("work")
    check(q.result("s") == (0, "S \nfirst half\nsecond half\n"), f"result {q.result('s')!r}")


@test
def duplicate_submits():
    for _ in range(4):
        q = Q(jitter=True)
        ps = [q.start("submit", "d", data=f"up p{i}\n") for i in range(6)]
        codes = [q.wait(p)[0] for p in ps]
        check(sorted(codes) == [0, 3, 3, 3, 3, 3], f"concurrent duplicate submits exited {codes}")
        q.run("work")
        check(q.result("d") == (0, f"P{codes.index(0)} \n"), "payload is not the winner's")


@test
def many_workers():
    for _ in range(1):
        q = Q(jitter=True)
        ids = [f"j{i}" for i in range(12)]
        for i, id in enumerate(ids):
            q.submit(id, None, *(["--after", ids[i - 5]] if i >= 5 and i % 2 else []))
        workers = [q.start("work") for _ in range(4)]
        more = [q.start("submit", f"x{i}", data=f"up x{i}\n") for i in range(4)]
        while any(w.poll() is None for w in workers):
            c = q.counts()
            check(12 <= sum(c.values()) <= 16, f"counts is not a snapshot: {c}")
        for p in workers + more:
            check(q.wait(p, 30)[0] == 0, "worker or submit failed")
        q.run("work", timeout=120)
        runs = q.lines("runs")
        check(sorted(runs) == sorted(ids + [f"x{i}" for i in range(4)]), f"jobs did not run exactly once: {runs}")
        for i, id in enumerate(ids):
            if i >= 5 and i % 2:
                check(runs.index(ids[i - 5]) < runs.index(id), "ran before its dependency")
            check(q.result(id) == (0, id.upper() + " \n"), f"result of {id}")


@test
def work_waits_for_others():
    q = Q()
    q.submit("a", "gate a\n")
    q.submit("b", "up b\n", "--after", "a")
    w1 = q.start("work", "--once")
    q.pid("a.pid")
    w2 = q.start("work")
    time.sleep(0.4)
    check(w2.poll() is None, "work gave up while another worker's job was running")
    check(q.status("a") == "running" and q.result("a")[0] == 1, "running job")
    check(q.run("work", "--once")[0] == 5, "a running job was taken again")
    q.touch("a.go")
    check(q.wait(w1)[0] == 0 and q.wait(w2)[0] == 0, "workers")
    check(q.status("b") == "done" and q.lines("runs") == ["a", "b"], "b")


@test
def dead_worker():
    for attempts, end in ((3, "ready"), (1, "failed")):
        q = Q()
        q.submit("a", "gate a\n", "--max-attempts", str(attempts))
        q.submit("b", "up b\n", "--after", "a")
        w = q.start("work")
        handler = q.pid("a.pid")
        q.kill(w)
        check(alive(handler), "handler should outlive the worker")
        check(q.status("a") == "running", "handler still alive, so still running")
        check(q.run("work", "--once")[0] == 5, "started a second attempt while the first handler was alive")
        q.touch("a.go")
        q.until(lambda: not alive(handler), "handler exit")
        time.sleep(0.05)
        check(q.status("a") == end, f"after the orphaned handler exited: {q.status('a')}, wanted {end}")
        check(q.result("a")[0] == 1, "output of a dead worker's handler became a result")
        check(q.run("work")[0] == 0, "work")
        check(q.status("b") == ("done" if attempts > 1 else "cancelled"), "dependent")
        check(q.lines("runs").count("a") == (2 if attempts > 1 else 1), "attempts")


@test
def surviving_grandchild():
    q = Q()
    q.submit("a", "child a\n", "--max-attempts", "1")
    w = q.start("work")
    child, handler = q.pid("a.child"), q.pid("a.pid")
    q.kill(w)
    q.touch("a.go")
    q.until(lambda: not alive(handler), "handler exit")
    check(alive(child) and q.status("a") == "running", "a process the handler started is still alive")
    os.kill(child, signal.SIGKILL)
    q.until(lambda: not alive(child), "child exit")
    check(q.status("a") == "failed", "job after everything died")


@test
def cancel_running():
    for orphan in (False, True):
        q = Q()
        q.submit("a", "child a\n")
        q.submit("b", "up b\n", "--after", "a")
        w = q.start("work")
        child, handler = q.pid("a.child"), q.pid("a.pid")
        if orphan:
            q.kill(w)
        check(q.run("cancel", "a")[0] == 0, "cancel")
        check(not alive(handler) and not alive(child), "cancel returned with processes of the job alive")
        check(q.status("a") == "cancelled" and q.status("b") == "cancelled" and q.result("a")[0] == 1, "state")
        check(q.run("cancel", "a")[0] == 1, "cancel twice")
        if not orphan:
            check(q.wait(w)[0] == 0, "worker after a cancel")
        check(q.lines("runs") == ["a"], "ran again")


@test
def cancel_races():
    def one(i):
        q = Q(jitter=True)
        q.submit("s", "slow s\n" if i % 2 else "up s\n")
        w = q.start("work")
        time.sleep((i % 8) * 0.012)
        code = q.run("cancel", "s")[0]
        ended = q.lines("s.end")
        handler = q.lines("s.pid")
        if code == 0:
            check(not handler or not alive(int(handler[0])), "handler alive after cancel")
        check(q.wait(w)[0] == 0, "worker")
        time.sleep(0.5 if code == 0 and i % 2 else 0)
        if code == 0:
            check(q.status("s") == "cancelled" and q.result("s")[0] == 1, f"cancel returned 0, job is {q.status('s')}")
            check(q.lines("s.end") == ended, "the handler kept running after cancel returned")
        else:
            check(code == 1 and q.status("s") == "done" and q.result("s")[0] == 0, f"cancel {code}, {q.status('s')}")
        q.close()

    with ThreadPoolExecutor(8) as ex:
        list(ex.map(one, range(24)))


def crash_sweep(setup, op, data, verify):
    """Kill `op` before and after each external command it runs, then verify."""

    def one(k, when):
        q = Q()
        try:
            ctx = setup(q)
            env = dict(q.env, CRASH_AT=str(k), CRASH_WHEN=when, CRASH_COUNT=q.path("count"))
            q.run(*op, data=data, env=env)
            crashed = len(q.lines("count")) >= k
            if crashed:
                try:
                    verify(q, ctx)
                except Failure as e:
                    raise Failure(f"spool {' '.join(op)} killed {when} external command #{k}: {e}")
            return crashed
        finally:
            q.close()

    # every command boundary at first, then every third one
    ks = list(range(1, 31)) + list(range(33, 400, 3))
    with ThreadPoolExecutor(12) as ex:
        for i in range(0, len(ks), 6):
            results = list(ex.map(lambda a: one(*a), [(k, w) for k in ks[i:i + 6] for w in ("before", "after")]))
            if not any(results[-2:]):
                return


@test
def crash_in_submit():
    def verify(q, after):
        total = sum(q.counts().values())
        s = q.status("n")
        base = 1 if after else 0
        if s == "exit4":
            check(total == base, f"{total} jobs counted")
            q.submit("n", "up n x\ny\n")
        else:
            check(total == base + 1, f"job is {s} but {total} jobs counted")
        q.submit("m")
        check(q.run("work")[0] == 0, "work")
        check(q.result("n") == (0, "N x\ny\n"), f"payload was damaged: {q.status('n')} {q.result('n')!r}")
        check(q.status("m") == "done" and q.lines("runs").count("n") == 1, "queue damaged")

    crash_sweep(lambda q: False, ["submit", "n"], "up n x\ny\n", verify)

    def dep(q):
        q.submit("d")
        return True

    crash_sweep(dep, ["submit", "n", "--after", "d"], "up n x\ny\n", verify)


@test
def crash_in_work():
    for attempts, payload in (("2", "up a\n"), ("1", "up a\n")):
        def setup(q):
            q.submit("a", payload, "--max-attempts", attempts)
            q.submit("b", "up b\n", "--after", "a")

        def verify(q, _):
            q.until(lambda: q.status("a") != "running", "the job to leave running")
            s = q.status("a")
            check(s in ("ready", "done", "failed"), f"job is {s}")
            check(sum(q.counts().values()) == 2, f"counts {q.counts()}")
            started = q.lines("runs").count("a")
            check(q.run("work")[0] == 0, "work")
            end = q.status("a")
            if payload.startswith("fail"):
                check(end == "failed", end)
            elif attempts == "2":
                check(end == "done", end)
            else:
                check(end in ("done", "failed"), end)
            if end == "done":
                check(q.result("a") == (0, "A \n") and q.status("b") == "done", "result or dependent")
                check(s != "done" or q.lines("runs").count("a") == started, "a done job ran again")
            else:
                check(q.status("b") == "cancelled", "dependent of a failed job")
            check(q.lines("runs").count("a") <= int(attempts), "more handler starts than attempts")

        crash_sweep(setup, ["work", "--once"], None, verify)


@test
def crash_in_cancel():
    def setup_chain(q):
        q.submit("a")
        q.submit("b", "up b\n", "--after", "a")
        q.submit("c", "up c\n", "--after", "b")

    def verify_chain(q, _):
        a = q.status("a")
        check(a in ("ready", "cancelled"), a)
        want = ["waiting"] * 2 if a == "ready" else ["cancelled"] * 2
        check([q.status("b"), q.status("c")] == want, f"a is {a}, b and c are {q.status('b')} {q.status('c')}")
        check(q.run("cancel", "a")[0] in (0, 1), "cancel again")
        check(q.counts()["cancelled"] == 3, f"{q.counts()}")

    crash_sweep(setup_chain, ["cancel", "a"], None, verify_chain)

    def setup_running(q):
        q.submit("a", "child a\n")
        q.submit("b", "up b\n", "--after", "a")
        w = q.start("work")
        return w, q.pid("a.child"), q.pid("a.pid")

    def verify_running(q, ctx):
        w, child, handler = ctx
        a = q.status("a")
        check(a in ("running", "cancelled"), a)
        check(q.run("cancel", "a")[0] in (0, 1), "cancel again")
        check(not alive(handler) and not alive(child), "cancel returned with processes of the job alive")
        check(q.status("a") == "cancelled" and q.status("b") == "cancelled", "state")
        check(q.wait(w)[0] == 0, "worker")

    crash_sweep(setup_running, ["cancel", "a"], None, verify_running)


def main():
    make_shims()
    failed = []

    def run_one(fn):
        try:
            fn()
        except Failure as e:
            return f"FAIL {fn.__name__}: {e}"
        except Exception:
            return f"FAIL {fn.__name__}: {traceback.format_exc()}"

    # close every queue's processes, whatever happened
    queues = []
    init = Q.__init__

    def tracked(self, *a, **k):
        queues.append(self)
        init(self, *a, **k)

    Q.__init__ = tracked
    with ThreadPoolExecutor(3) as ex:
        for msg in ex.map(run_one, TESTS):
            if msg:
                print(msg[:1500], flush=True)
                failed.append(msg)
    for q in queues:
        q.close()
    shutil.rmtree(ROOT, ignore_errors=True)
    if not failed:
        print("PASS " + sys.argv[2])


main()
