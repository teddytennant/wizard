"""Where a run's commands execute: one helper process per run, alive as long as the run.

On Linux the helper has its own mount namespace. `/tmp` is private to the run, but for the paths there its task names. A fork's
copy of the files is mounted at the path the original had, because the conversation it inherited is full of that path and would
otherwise edit the original. Ignored folders come from the parent through an overlay, so eight forks of a project share one 5 GB
`target/`.

This keeps runs out of each other's way. It is not a security boundary: commands run as you, with your network and your home.

Every process a command leaves behind is adopted by the helper and killed when the run ends.
"""
import errno
import functools
import json
import os
import select
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from .store import LabError, python, surroundings

LINUX = sys.platform == "linux"
GRACE = 10  # seconds an agent that ran out of time gets to stop by itself
OVERTIME = signal.SIGALRM
MOST = 1 << 30  # bytes a command may print before it is killed: `yes` fills a disk in a minute


class Box:
    """The driver's side."""

    def __init__(self, dir: str, top: str, files: str, tmp: Path, layers=(), private=True, mounts=None, hide=(), env=None):
        self.dir, self.tmp, self.private = dir, tmp, private
        setup = {"dir": dir, "top": top, "files": files, "tmp": str(tmp), "layers": list(layers), "private": private, "mounts": mounts or {}, "hide": list(hide)}
        self.proc = subprocess.Popen(python("from lab.box import serve; serve()"), stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                     env={**surroundings(), **(env or {})}, start_new_session=True, text=True)
        ready = self.ask(setup)
        if "error" in ready:
            self.close()
            raise LabError(ready["error"])

    def ask(self, message: dict) -> dict:
        try:
            self.proc.stdin.write(json.dumps(message) + "\n")
            self.proc.stdin.flush()
            line = self.proc.stdout.readline()
        except (BrokenPipeError, ValueError):
            line = ""
        if not line:
            raise LabError(f"the process running this run's commands died (exit {self.proc.wait()})")
        return json.loads(line)

    def run(self, command: str, timeout: float, out: str, limit: int, *, hook_output=False) -> dict:
        """Run a command with its output going to the file `out`, a path in the box.

        Gives exit, secs, killed (why, or ""), whether something it left in the background still `writes`, the size of the output in
        bytes, and its text: all of it as `start` if it has at most `limit` characters, else as much from the `start` and the `end`.
        A file with no more than that, and nobody writing to it, is removed. One that is still needed and was deleted is `lost`. With `trouble` it did not run.
        """
        return self.ask({"command": command, "timeout": timeout, "out": out, "limit": limit, "hook_output": hook_output})

    def edit(self, path: str, old: str, new: str) -> dict:
        """Replace `old` by `new` in a file. Gives an error, or whether the file was created."""
        return self.ask({"edit": os.path.join(self.dir, path), "old": old, "new": new})

    def reveal(self, folder: str, at: str):
        """Put a copy of something in a folder that is hidden from the run at the path `at`, which is empty for everyone else."""
        done = self.ask({"reveal": folder, "at": at})
        if "error" in done:
            raise LabError(f"could not copy {folder} for the check: {done['error']}")

    def bind(self, path: str):
        """Put what is really at a path in /tmp into the run's /tmp."""
        done = self.ask({"bind": path, "from": os.path.realpath(path)})  # a link would lead to the run's own /tmp in there
        if "error" in done:
            raise LabError(f"could not give the run {path}: {done['error']}")

    def close(self):
        try:
            self.proc.stdin.close()
        except BrokenPipeError:
            pass
        try:
            self.proc.wait(10)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            self.proc.wait()
        self.proc.stdout.close()


@functools.cache
def private_mounts() -> str:
    """Why this machine cannot give a run its own mounts, or "" if it can."""
    if not LINUX:
        return "forks need Linux (each one mounts its files at the original path)"
    probe = subprocess.run(python("from lab.box import isolate; isolate()"), capture_output=True, text=True)
    if probe.returncode:
        return f"forks need user namespaces, which are off here ({probe.stderr.strip().splitlines()[-1]})"
    return ""


@functools.cache
def libc():
    import ctypes
    return ctypes.CDLL(None, use_errno=True)


def syscall(name: str, *args):
    import ctypes
    if getattr(libc(), name)(*args) != 0:
        code = ctypes.get_errno()
        raise OSError(code, f"{name}: {os.strerror(code)}")


def mount(source, target, kind=None, flags=0, options=None):
    encode = lambda s: None if s is None else os.fsencode(s)
    syscall("mount", encode(source), encode(target), encode(kind), flags, encode(options))


# The helper's side, in its own process.

BIND, REC, PRIVATE = 4096, 16384, 1 << 18


def isolate():
    """Enter a mount namespace where nothing mounted is visible outside, still as the same user."""
    uid, gid = os.getuid(), os.getgid()
    syscall("unshare", 0x10000000 | 0x00020000)  # CLONE_NEWUSER | CLONE_NEWNS
    Path("/proc/self/setgroups").write_text("deny")
    Path("/proc/self/uid_map").write_text(f"{uid} {uid} 1")
    Path("/proc/self/gid_map").write_text(f"{gid} {gid} 1")
    mount(None, "/", None, REC | PRIVATE)


def overlay(target: str, lower: list, upper: str, work: str):
    for path in (target, upper, work):
        os.makedirs(path, exist_ok=True)
    escape = lambda p: p.replace("\\", "\\\\").replace(":", "\\:").replace(",", "\\,")
    options = f"lowerdir={':'.join(map(escape, lower))},upperdir={escape(upper)},workdir={escape(work)},userxattr"
    if len(os.fsencode(options)) >= os.sysconf("SC_PAGE_SIZE"):
        raise OSError(f"it is the {len(lower)}th fork of a fork, too many for the kernel to lay {target} over each other. Fork an earlier one")
    mount("overlay", target, "overlay", 0, options)


def arrange(setup: dict) -> dict:
    """Gives the folders it hid, still open, for `reveal`, and the real /tmp for `bind`."""
    isolate()
    hidden = {path: os.open(path, os.O_PATH) for path in ("/tmp", *setup["hide"]) if os.path.isdir(path)}
    # Folders the new /tmp would hide are held open and mounted back.
    home = os.environ["LAB_HOME"]
    keep = dict(sorted({**setup["mounts"], home: home, setup["top"]: setup["files"]}.items(), key=lambda item: len(item[0])))
    held = {target: os.open(source, os.O_PATH) for target, source in keep.items()}
    laid = {}
    for layer in setup["layers"]:
        if os.path.isdir(layer["lower"][-1]):
            target = os.path.join(setup["files"], layer["path"])
            overlay(target, layer["lower"], layer["upper"], layer["work"])
            if target.startswith("/tmp/") and not any(Path(target).is_relative_to(place) for place in (setup["files"], setup["tmp"], home)):
                laid[target] = os.open(target, os.O_PATH)  # the new /tmp hides this one too
    mount(setup["tmp"], "/tmp", None, BIND | REC)
    for target, fd in held.items():
        if target != keep[target] or target.startswith("/tmp/") or target == home and setup["files"] != setup["top"] and Path(home).is_relative_to(setup["top"]):
            source = f"/proc/self/fd/{fd}"
            if os.path.isdir(source):
                os.makedirs(target, exist_ok=True)
            elif not os.path.exists(target):
                os.makedirs(os.path.dirname(target), exist_ok=True)
                open(target, "x").close()
            mount(source, target, None, BIND | REC)
        os.close(fd)
    for target, fd in laid.items():
        os.makedirs(target, exist_ok=True)
        mount(f"/proc/self/fd/{fd}", target, None, BIND | REC)
        os.close(fd)
    for path in setup["hide"]:
        cover(path, setup["top"])
    return hidden


def cover(path: str, but: str):
    """An empty folder in place of `path`, in this namespace, with only the directory `but` left if that is in it."""
    if not os.path.isdir(path):
        return
    kept = os.open(but, os.O_PATH) if Path(but).is_relative_to(path) else None
    mount("tmpfs", path, "tmpfs", 0, "size=64m")
    if kept is not None:
        os.makedirs(but)
        mount(f"/proc/self/fd/{kept}", but, None, BIND | REC)
        os.close(kept)


def bind(ask: dict, hidden: dict) -> dict:
    target, source = ask["bind"], ask["from"]
    if source.startswith("/tmp/"):
        source = f"/proc/self/fd/{hidden['/tmp']}/{source.removeprefix('/tmp/')}"
    try:
        if os.path.isdir(source):
            os.makedirs(target, exist_ok=True)
        else:
            os.makedirs(os.path.dirname(target), exist_ok=True)
            open(target, "a").close()
        mount(source, target, None, BIND | REC)
        return {}
    except OSError as error:
        return {"error": str(error)}


def reveal(ask: dict, hidden: dict) -> dict:
    folder, name = os.path.split(ask["reveal"])
    try:
        os.makedirs(ask["at"], exist_ok=True)
        mount("tmpfs", ask["at"], "tmpfs")
        shutil.copytree(f"/proc/self/fd/{hidden[folder]}/{name}", ask["at"], symlinks=True, dirs_exist_ok=True)
        return {}
    except (OSError, shutil.Error) as error:
        return {"error": str(error)}


def behind():
    """Run a command, given as its time limit (0 for none), its text and the folders it should find empty. Nothing it started is left
    after it, not even if we are killed. Past the limit it is asked to stop, and has a moment to say what it spent. We end by `OVERTIME`
    then, which no command can look like: one killed by a signal is 128 + the signal here, as in any shell.
    """
    limit, command, *folders = sys.argv[1:]
    signal.signal(signal.SIGTERM, leave)
    if folders:
        isolate()
        for folder in folders:
            cover(folder, os.getcwd())
        os.chdir(os.getcwd())  # or `..` would still be the folder below the cover
    if LINUX:
        syscall("prctl", 1, signal.SIGTERM, 0, 0, 0)  # PR_SET_PDEATHSIG, which entering a namespace clears
        syscall("prctl", 36, 1, 0, 0, 0)  # PR_SET_CHILD_SUBREAPER
    proc = subprocess.Popen(["bash", "-c", command], start_new_session=True)
    code = None
    try:
        code = proc.wait(float(limit) or None)
    except (subprocess.TimeoutExpired, EOFError):
        os.killpg(proc.pid, signal.SIGTERM)
        try:
            proc.wait(GRACE)
        except (subprocess.TimeoutExpired, EOFError):
            pass
    LEAVING.append(True)
    kill(proc)
    if LINUX:
        reap()
    if code is None:
        signal.signal(OVERTIME, signal.SIG_DFL)
        os.kill(os.getpid(), OVERTIME)
    sys.exit(code if code >= 0 else 128 - code)


def children(pid: int) -> list:
    try:
        return [int(p) for t in os.listdir(f"/proc/{pid}/task") for p in Path(f"/proc/{pid}/task/{t}/children").read_text().split()]
    except OSError:
        return []


def reap():
    """Kill everything below this process. Killing a parent hands its children to us, so go round until there are none."""
    LEAVING.append(True)
    while pids := children(os.getpid()):
        for pid in pids:
            try:
                os.kill(pid, signal.SIGKILL)
                os.waitpid(pid, 0)
            except (ProcessLookupError, ChildProcessError):
                pass


def kill(proc):
    try:
        os.killpg(proc.pid, signal.SIGKILL)
    except ProcessLookupError:
        pass
    proc.wait()


LONG = 100_000  # bytes of a command. The kernel takes 128 KB in one argument
LONG_WAY = 'set -- "$(<"$1")"; eval "set --\n$1"'  # the command from a file, as `bash -c` would run it


def execute(ask: dict, dir: str) -> dict:
    """What keeps a command from running is the model's to hear, and often its own doing: a full /tmp, or none."""
    try:
        # By this and not by its name from here on, since the command may delete it or the folder it is in.
        out = place_for(ask["out"])
    except OSError as error:
        return not_run(error)
    try:
        result = follow(ask, dir, out)
        if ask.get("hook_output"):
            # Native hooks get the first 32 KiB, not the model's head/tail view.
            # The output path may already have been removed, but we still own the fd.
            data = os.pread(out.fileno(), 32769, 0)
            result["hook_output"] = data[:32768].decode(errors="ignore")
            if len(data) > 32768:
                result["hook_output"] += "\n... [tool output truncated]"
        return result
    except OSError as error:
        return not_run(error)
    finally:
        if out not in LOOSE:
            out.close()


def place_for(path: str):
    try:
        os.makedirs(os.path.dirname(path), exist_ok=True)
        return open(path, "w+b", buffering=0)
    except OSError:  # a command put something else there, and only another can take it away
        return tempfile.TemporaryFile(buffering=0)


def not_run(error: OSError) -> dict:
    words = f"The command could not be run: {error}\n"
    return {"exit": 126, "killed": "", "secs": 0.0, "writes": False, "lost": False, "size": len(words), "start": words, "end": "", "trouble": str(error)}


def follow(ask: dict, dir: str, out) -> dict:
    start, there, script = time.monotonic(), dir, f"{ask['out']}.sh"
    while not os.path.isdir(there):  # a command before this one deleted it, and the next can only make it again if it runs
        there = os.path.dirname(there)
    if there != dir:
        out.write(f"[{dir} is gone, so this ran in {there}]\n".encode(errors="surrogateescape"))
    argv, text = ["bash", "-c", ask["command"]], ask["command"].encode(errors="surrogateescape")
    if len(text) > LONG:
        Path(script).write_bytes(text)
        argv = ["bash", "-c", LONG_WAY, "bash", script]
    proc = subprocess.Popen(argv, cwd=there, stdin=subprocess.DEVNULL, stdout=out, stderr=out, start_new_session=True, env={**os.environ, "LAB_LIMIT": str(ask["timeout"])})
    killed = ""
    while proc.poll() is None:
        left = ask["timeout"] - (time.monotonic() - start)
        if left <= 0:
            killed = f"after {ask['timeout']}s; pass a longer timeout if it needs one"
        elif os.fstat(out.fileno()).st_size > MOST:
            killed = f"because it printed more than {MOST >> 30} GB"
        else:
            # The driver only writes again after we answer, so stdin being readable means it is gone.
            ready = select.select([sys.stdin, ENDED[0]], [], [], min(left, 1))[0]
            tend()
            if ENDED[0] in ready:
                os.read(ENDED[0], 4096)
            if sys.stdin not in ready:
                continue
        kill(proc)
        if not killed:
            raise EOFError
    # A shell killed by a signal is 128 + the signal, as in any shell.
    code = proc.returncode if proc.returncode >= 0 else 128 - proc.returncode
    if len(text) > LONG:
        Path(script).unlink(missing_ok=True)
    if writes := bool(writers(out)):
        LOOSE.append(out)
    return {"exit": code, "killed": killed, "secs": round(time.monotonic() - start, 3), "writes": writes, **read(ask["out"], out, ask["limit"], writes)}


LOOSE = []  # the output of commands that left something behind which still writes to it


def writers(file) -> list:
    """The processes below this one that have a file open as their output."""
    if not LINUX:
        return []
    out, found, below = os.fstat(file.fileno()), [], children(os.getpid())
    for pid in below:
        below += children(pid)  # the loop comes to them too
        for fd in (1, 2):
            try:
                if os.path.samestat(os.stat(f"/proc/{pid}/fd/{fd}"), out):
                    found.append(pid)
                    break
            except OSError:
                pass  # it ended, or closed it
    return found


def tend():
    """Hold what runs in the background to the same limit on what it prints."""
    for file in LOOSE[:]:
        pids = writers(file)
        for pid in pids if os.fstat(file.fileno()).st_size > MOST else ():
            try:
                os.kill(pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
        if not pids:
            LOOSE.remove(file)
            file.close()


def read(path: str, file, limit: int, keep=False) -> dict:
    """What is in it, and whether it is `lost`: the text does not have all of it, or not yet, and it is no longer at its path."""
    size = os.fstat(file.fileno()).st_size
    start, end = os.pread(file.fileno(), 4 * limit + 4, 0), b""  # a character has at most 4 bytes
    if size > len(start):
        from_ = max(size - 4 * limit, len(start))
        end = os.pread(file.fileno(), size - from_, from_)
    text = start.decode(errors="replace")
    whole = not end and len(text) <= limit
    try:
        there = os.path.samestat(os.stat(path), os.fstat(file.fileno()))
    except OSError:
        there = False
    if whole and not keep:
        if there:
            os.unlink(path)
        return {"size": size, "start": text, "end": "", "lost": False}
    if not there and not keep:  # put back, for the model is told of it
        try:
            os.makedirs(os.path.dirname(path), exist_ok=True)
            file.seek(0)
            with open(path, "wb") as again:
                shutil.copyfileobj(file, again)
            there = True
        except OSError:
            pass
    if whole:
        return {"size": size, "start": text, "end": "", "lost": not there}
    return {"size": size, "start": text[:limit], "end": (text + end.decode(errors="replace"))[-limit:], "lost": not there}


def put(path: Path, data: bytes):
    """Write a file whole or not at all: on a full disk it stays as it is. It keeps its mode, and a link stays one."""
    path = Path(os.path.realpath(path))
    if path.exists() and not os.access(path, os.W_OK):
        raise PermissionError(errno.EACCES, os.strerror(errno.EACCES))
    near = path.with_name(f".lab-edit-{os.getpid()}")
    try:
        near.unlink(missing_ok=True)
        with open(os.open(near, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600 if path.exists() else 0o666), "wb") as file:
            file.write(data)
            file.flush()
            os.fsync(file.fileno())
        if path.exists():
            shutil.copymode(path, near)
        os.replace(near, path)
    except OSError as error:
        near.unlink(missing_ok=True)
        if error.errno not in (errno.EACCES, errno.EPERM, errno.EBUSY) or not path.exists():
            raise
        within(path, data)  # a folder that takes no new files, or a file that is mounted


def within(path: Path, data: bytes):
    """Write over a file in place. What needs more room comes first, so that a full disk is found while the old text is still there."""
    with open(path, "r+b", buffering=0) as file:
        size = os.fstat(file.fileno()).st_size
        try:
            for start, part in ((size, data[size:]), (0, data[:size])):
                file.seek(start)
                while part:
                    part = part[file.write(part):]
        except OSError:
            file.truncate(size)
            raise
        file.truncate(len(data))


def edit(ask: dict) -> dict:
    path, old, new = Path(ask["edit"]), ask["old"], ask["new"]
    try:
        if not old:
            if path.exists():
                return {"error": "it already exists; give the text to replace in `old`"}
            path.parent.mkdir(parents=True, exist_ok=True)
            put(path, new.encode())
            return {"created": True}
        data = path.read_bytes().decode()
        if "\r\n" in data and "\r\n" not in old:
            old, new = old.replace("\n", "\r\n"), new.replace("\n", "\r\n")
        found = data.count(old)
        if found != 1:
            return {"error": f"`old` appears {found} times in it, not once. " + ("Include more of the lines around it" if found else "Read the file again")}
        put(path, data.replace(old, new).encode())
        return {"created": False}
    except UnicodeDecodeError:
        return {"error": "it is not UTF-8 text"}
    except OSError as error:
        return {"error": error.strerror}


LEAVING = []
ENDED = []  # a pipe that gets a byte when a child ends. A pidfd would do, but the Pythons of uv can't open one


def leave(*_):
    """Once: the kernel sends the signal for the parent's thread and again for the parent, and a second one would end the cleaning up."""
    if not LEAVING:
        LEAVING.append(True)
        raise EOFError


def serve():
    signal.signal(signal.SIGINT, signal.SIG_IGN)
    signal.signal(signal.SIGTERM, leave)
    ENDED.extend(os.pipe())
    os.set_blocking(ENDED[1], False)
    signal.set_wakeup_fd(ENDED[1], warn_on_full_buffer=False)
    signal.signal(signal.SIGCHLD, lambda *_: None)
    line = sys.stdin.readline()
    if not line:  # the driver was killed before it could say
        return
    setup = json.loads(line)
    try:
        if setup["private"]:
            hidden = arrange(setup)
        if LINUX:
            syscall("prctl", 36, 1, 0, 0, 0)  # PR_SET_CHILD_SUBREAPER
        reply = {"ok": True}
    except OSError as error:
        reply = {"error": f"could not set up {setup['dir']} for this run: {error}"}
    try:
        print(json.dumps(reply), flush=True)
        while True:
            while LOOSE and not select.select([sys.stdin], [], [], 1)[0]:
                tend()
            if not (line := sys.stdin.readline()):
                break
            ask = json.loads(line)
            print(json.dumps(edit(ask) if "edit" in ask else reveal(ask, hidden) if "reveal" in ask else bind(ask, hidden) if "bind" in ask else execute(ask, setup["dir"])), flush=True)
    except EOFError:
        pass
    except BrokenPipeError:  # the driver is gone
        os.dup2(os.open(os.devnull, os.O_WRONLY), 1)  # or Python tries once more on the way out, and complains
    finally:
        if LINUX:
            reap()

