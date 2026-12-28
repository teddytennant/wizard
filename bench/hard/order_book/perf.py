import hashlib, math, os, resource, signal, subprocess, sys, tempfile, time


def run(argv, data, limit=60.0, cwd=None):
    """Run argv with data on stdin. Returns (cpu_seconds, returncode, stdout). rc is None if it used `limit` seconds of CPU, or hangs."""
    def allow():
        resource.setrlimit(resource.RLIMIT_CPU, (math.ceil(limit), math.ceil(limit) + 1))
    with tempfile.TemporaryFile() as fin, tempfile.TemporaryFile() as fout:
        fin.write(data)
        fin.seek(0)
        p = subprocess.Popen(argv, stdin=fin, stdout=fout, stderr=subprocess.DEVNULL, cwd=cwd, preexec_fn=allow)
        end = time.monotonic() + 60 + 20 * limit  # only for what hangs: on a busy machine a second of CPU takes longer
        nap = 0.002
        while True:
            pid, status, ru = os.wait4(p.pid, os.WNOHANG)
            if pid:
                break
            if time.monotonic() > end:
                p.send_signal(signal.SIGKILL)
                os.wait4(p.pid, 0)
                p.returncode = -9
                return limit, None, b""
            time.sleep(nap)
            nap = min(nap * 1.5, 0.02)
        p.returncode = os.waitstatus_to_exitcode(status)
        if p.returncode in (-signal.SIGXCPU, -signal.SIGKILL):
            return limit, None, b""
        fout.seek(0)
        return ru.ru_utime + ru.ru_stime, p.returncode, fout.read()


def calibrate():
    """CPU seconds for a fixed pure-Python loop: the yardstick for every time limit."""
    best = 9e9
    for _ in range(3):
        t = time.process_time()
        d, x = {}, 1
        for i in range(600000):
            x = (x * 1103515245 + 12345) & 0x7FFFFFFF
            d[x & 4095] = i
        best = min(best, time.process_time() - t)
    return best


def digest(b):
    return hashlib.sha256(b).hexdigest()


def fail(msg):
    print("FAIL:", msg)
    sys.exit(1)
