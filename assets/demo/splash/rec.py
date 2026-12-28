import subprocess, time, os, sys, signal
# Records the splash for real: cage (wlroots, headless) runs foot, foot runs wizard once the `go` file exists.
# grim copies the screen as fast as it can (about 60 per second, cursor included) into WORK/frames/<ms>.ppm,
# and a virtual pointer (vp.py, the same protocol wlrctl uses, but kept alive) sweeps across the hat and clicks.
# Nothing is drawn but by wizard, foot and the compositor. Usage: WORK=dir rec.py EVENTS_FILE SECONDS
import subprocess, time, os, sys, signal
R = os.environ["WORK"]; sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
os.environ.update(XDG_RUNTIME_DIR=os.environ.get("XDG_RUNTIME_DIR", "/run/user/%d" % os.getuid()), WAYLAND_DISPLAY="wayland-0")
import vp
G = "grim"; W = "wtype"
out = sys.argv[1]; total = float(sys.argv[2])
for f in (R + "/go", out):
    if os.path.exists(f): os.remove(f)
cage = subprocess.Popen([R + "/up.sh"], stdout=open(R + "/cage.log", "w"), stderr=subprocess.STDOUT, start_new_session=True)
for _ in range(200):
    if subprocess.run([G, "-t", "ppm", "/dev/null"], env=os.environ).returncode == 0: break
    time.sleep(0.1)
time.sleep(2.0)
subprocess.run([W, "-M", "shift", "-m", "shift"])      # a keyboard, so foot gets focus
ptr = vp.Pointer(); ptr.move(1279, 719)
time.sleep(0.5)
import threading, shutil
FR = R + "/frames"; shutil.rmtree(FR, ignore_errors=True); os.makedirs(FR)
stop = threading.Event()
def grab():
    while not stop.is_set():
        subprocess.run([G, "-c", "-t", "ppm", f"{FR}/{int(time.time()*1000)}.ppm"])
th = threading.Thread(target=grab); th.start()
time.sleep(0.3)
t0 = time.time()
log = open(out + ".events", "w")
def ev(s): log.write(f"{time.time()-t0:.3f} {s}\n"); log.flush()
time.sleep(0.4)
open(R + "/go", "w").close(); ev("go")
cur = [1279.0, 719.0]
def move_to(x, y, dur, ease=True):
    steps = max(2, int(dur / 0.03)); t1 = time.time(); x0, y0 = cur
    for i in range(1, steps + 1):
        u = i / steps
        if ease: u = u * u * (3 - 2 * u)
        ptr.move(x0 + (x - x0) * u, y0 + (y - y0) * u)
        d = t1 + i * dur / steps - time.time()
        if d > 0: time.sleep(d)
    cur[0], cur[1] = x, y
try:
    time.sleep(1.5); ev("sweep start")
    move_to(1000, 440, 0.4)
    move_to(260, 430, 1.3, ease=False); ev("sweep left done")
    move_to(640, 170, 0.55)
    time.sleep(0.15); ev("click")
    ptr.button(True); time.sleep(0.08); ptr.button(False)
    time.sleep(1.4)
    move_to(1279, 719, 0.5); ev("exit")
    rest = total - (time.time() - t0)
    if rest > 0: time.sleep(rest)
finally:

    stop.set(); th.join()
    try: os.killpg(cage.pid, signal.SIGKILL)
    except Exception: pass

os._exit(0)
