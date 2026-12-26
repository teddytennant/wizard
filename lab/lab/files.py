"""Snapshots of the project a run is on, one per step, in a git object store that all runs share.

Git is only the storage: it dedupes, across runs too, and its index makes the second `add` of a big tree cheap. The project's own `.git` is
saved beside the tree (everything but the objects, which a fork borrows), so `git log`, the branch and the staged changes are
as they were at that step.

Ignored files (target/, node_modules/, .venv/) and repositories inside this one are not in the snapshots. A fork gets the ones
there now, copy-on-write. Ignored is what the project's git ignores: a file it tracks is not, whatever .gitignore says, nor is one
that was in a snapshot before it was ignored. The run's /tmp is kept the same way.
"""
import errno
import fcntl
import hashlib
import io
import os
import re
import shlex
import shutil
import stat
import subprocess
import tarfile
import threading
from contextlib import contextmanager
from contextvars import ContextVar
from pathlib import Path

from .box import syscall
from .store import LabError, home, unlock, write

LIMIT, HEAVY = 200_000, 4 << 30  # files and bytes; past this a snapshot per step costs more than it is worth
MAKING = "lab-apply"  # and in a .git, for one file at a time
SKIP = ("objects", "worktrees", "modules", "lfs", "hooks", MAKING)
SHARED = ("refs/", "hooks/", "logs/refs/", "packed-refs", "reftable/", "config", "info/", "description", "shallow", "rr-cache/")  # in a worktree, the main repository's
OWN = ("config.worktree", "info/sparse-checkout")  # but these: the main repository's say nothing of its worktrees
CONFIGS = ("config", "config.worktree")
OURS = {"core.worktree": "..", "core.bare": "false"}  # what a fork's have to say, see `settle`
RAW = "* -text -filter -ident -working-tree-encoding -export-ignore -export-subst\n"  # the bytes on disk, whatever the project's .gitattributes make of them
PLAIN = {"GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": "/dev/null", "GIT_DEFAULT_REF_FORMAT": "files", "GIT_DEFAULT_HASH": "sha1"}  # our own repositories are the same whoever's machine this is


HOLDS = ContextVar("holds", default=())  # this thread's open locks. Its gits share them, so they last until git is done even if we are killed
ITS_HEAD = "head-of-this-worktree"  # see `pack`
STAGE = ".lab-apply"  # where `apply` prepares files, in the directory they are for


TMP = Path("/tmp")  # everyone's, where the paths are that a task names


@contextmanager
def hold(fd: int):
    """A lock on an open file, for this thread and every git it starts."""
    fcntl.flock(fd, fcntl.LOCK_EX)
    before = HOLDS.set((*HOLDS.get(), fd))
    try:
        yield
    finally:
        HOLDS.reset(before)
        unlock(fd)


def git_dirs(work: Path):
    """The directory with this checkout's HEAD and index, and the one with its objects, which differ in a worktree. None if `work` is not the
    top of one."""
    dot = work / ".git"
    try:
        if dot.is_file():
            own = (work / os.fsdecode(dot.read_bytes()).split("gitdir:", 1)[1].strip()).resolve()
            common = own / "commondir"
            if not own.is_dir():  # a worktree whose repository is gone
                return None
            return own, ((own / os.fsdecode(common.read_bytes()).strip()).resolve() if common.exists() else own)
        if (dot / "HEAD").is_file():
            return dot, dot
    except (OSError, IndexError, ValueError):  # not one of git's, or with a NUL in it
        pass
    return None


def git(own, *args, input=None, ok=(0,), objects=(), work=None) -> str:
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env.update(GIT_DIR=str(own), GIT_WORK_TREE=str(work or own), LC_ALL="C", GIT_ALTERNATE_OBJECT_DIRECTORIES=":".join(map(str, objects)))
    ran = subprocess.run(["git", "-c", "core.quotePath=false", "-c", "core.fsmonitor=false", "-c", "gc.auto=0", "-c", "maintenance.auto=false", "-c", f"core.hooksPath={os.devnull}", *args], cwd=work or own, env=env,
                         input=input and input.encode(errors="surrogateescape"), capture_output=True, pass_fds=HOLDS.get(),
                         start_new_session=True)  # what kills us and all we started lets it finish, or its lock on the repository would stay
    if ran.returncode not in ok:
        raise LabError(f"git {args[0]} failed on {own}: {ran.stderr.decode(errors='replace').strip()[-1000:]}")
    return ran.stdout.decode(errors="surrogateescape")


def checkout(work: Path) -> Path:
    """The top of the repository a directory is in. A run is one of the whole repository, or its commits would be of files no snapshot has.
    The directory itself if it is in none, or in one that ignores it, as a home directory kept in git does. The lab's own copies for trials are
    never part of what the lab's home happens to be in."""
    top = next((folder for folder in (work, *work.parents) if git_dirs(folder)), work)
    if top == work or work.is_relative_to(home()) and not top.is_relative_to(home()):
        return work
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_") or k.startswith("GIT_CONFIG")}
    asked = subprocess.run(["git", "check-ignore", "-q", "--no-index", str(work)], cwd=top, env=env, capture_output=True)
    return work if asked.returncode == 0 else top


def shared(name: str) -> bool:
    """Whether a file of a worktree's .git is that of the main repository."""
    return name.startswith(SHARED) and name not in OWN


def objects() -> Path:
    path = home() / "objects"
    path.mkdir(parents=True, exist_ok=True)
    return path


def prune(kept: list, alone: bool) -> int:
    """Delete the objects the runs in `kept` don't need. Unless this is `alone`, the last hour's stay: a run may not have written them down yet.

    Gives the bytes freed.
    """
    ids = sorted({id for run in kept for snap in (*run.snaps(), run.head["snapshots"] and Files(run).indexed()) if snap for id in snap.values()})
    store = home() / "prune.git"
    env = {**{k: v for k, v in os.environ.items() if not k.startswith("GIT_")}, **PLAIN, "GIT_DIR": str(store), "GIT_OBJECT_DIRECTORY": str(objects())}

    def git(*args) -> str:
        ran = subprocess.run(["git", *args], cwd="/", env=env, capture_output=True, text=True, pass_fds=HOLDS.get())
        if ran.returncode:
            raise LabError(f"could not clear {objects()}: git {args[0]} failed: {ran.stderr.strip()[-1000:]}")
        return ran.stdout

    def size() -> int:
        return sum(int(line.split()[1]) for line in git("count-objects", "-v").splitlines() if line.startswith("size")) * 1024
    with open(home() / "prune.lock", "w") as lock, hold(lock.fileno()):
        shutil.rmtree(store, ignore_errors=True)
        git("init", "-q", "--bare", str(store))
        write(store / "packed-refs", "".join(f"{id} refs/keep/{n:07}\n" for n, id in enumerate(ids)))
        if git("for-each-ref", "--format=%(objectname)").split() != ids:  # what it doesn't see it would delete
            raise LabError(f"could not clear {objects()}: git doesn't see all the snapshots to keep in {store}, so nothing was deleted")
        before = size()
        git("prune", f"--expire={'now' if alone else '1.hour.ago'}")
        return before - size()


def named(head: dict) -> list:
    """The paths in /tmp that the task of a run names, as they are in it."""
    return [os.path.relpath(path, TMP) for path in head["named"]]


def through(layer: dict, path: str):
    """Where a file of an overlay is, or None if the fork deleted it."""
    for folder in map(Path, (layer["upper"], *layer["lower"])):
        for part in Path(path).parts:
            alone = replaced(folder)
            folder /= part
            try:
                kind = os.lstat(folder).st_mode
            except OSError:
                if alone:
                    return None
                break
            if stat.S_ISCHR(kind):  # how an overlay marks what is deleted
                return None
        else:
            return folder
    return None


def replaced(folder: Path) -> bool:
    """Whether a folder of an overlay hides the one below: it was deleted and made again."""
    try:
        return os.getxattr(folder, "user.overlay.opaque", follow_symlinks=False) == b"y"
    except (OSError, AttributeError):  # it has no such mark, or this is not Linux
        return False


def mode_of(path: Path):
    """The mode of a regular file, None for anything else."""
    try:
        mode = os.lstat(path).st_mode
    except OSError:
        return None
    return stat.S_IMODE(mode) if stat.S_ISREG(mode) else None


class Changed(LabError):
    """Somebody wrote to a file between the look at it and the write."""


def sight(path: Path):
    """What gives away that a file was written to or replaced: its kind, size and time. None if there is no file."""
    try:
        was = os.lstat(path)
    except OSError:
        return None
    return None if stat.S_ISDIR(was.st_mode) else (stat.S_IFMT(was.st_mode), was.st_size, was.st_mtime_ns)


def under(root: Path, path: str):
    """The file at `path` in `root`, None if a folder on the way there is a link. What is behind it is another file, and it may be about to go."""
    return None if any((root / above).is_symlink() for above in Path(path).parents[:-1]) else root / path


def regular(path) -> bool:
    try:
        return stat.S_ISREG(os.lstat(path).st_mode)
    except OSError:
        return False


def odd(folder: str, names: list) -> list:
    """What can't be copied: the sockets and pipes that git and others keep beside their files."""
    paths = {name: os.path.join(folder, name) for name in names}
    return [name for name, path in paths.items() if not (regular(path) or os.path.islink(path) or os.path.isdir(path))]


def copy_live(source: Path, target: Path):
    """Copy a folder or a file that somebody may still be at work in: what is deleted meanwhile is not in the copy, nor is what is `odd`."""
    try:
        if source.is_dir() and not source.is_symlink():
            shutil.copytree(source, target, symlinks=True, ignore=odd)
        elif source.is_symlink() or regular(source):
            shutil.copy2(source, target, follow_symlinks=False)
    except FileNotFoundError:
        if os.path.lexists(source):
            raise
    except shutil.Error as error:
        if left := [(path, why) for path, _, why in error.args[0] if os.path.lexists(path)]:
            raise LabError(f"could not copy {left[0][0]}: {left[0][1]}" + (f" (and {len(left) - 1} more)" if len(left) > 1 else "")) from None


def exchange(made: Path, target: Path, both=True) -> bool:
    """In one step, put `made` at `target` and what is there at `made`. Without `both` there must be nothing at `target`.
    False if the file system or the C library can't do that."""
    try:
        syscall("renameat2", -100, os.fsencode(made), -100, os.fsencode(target), 2 if both else 1)
    except (AttributeError, OSError) as error:
        if isinstance(error, OSError) and error.errno not in (errno.EINVAL, errno.ENOSYS, errno.ENOTSUP):
            raise
        return False
    return True


def swap(made: Path, target: Path, was):
    """Put `made` at `target`, where `sight` saw `was`. If there is something else by now, that stays."""
    try:
        if exchange(made, target, bool(was)):
            if was and sight(made) != was:
                exchange(made, target)
                raise Changed(str(target))
        elif sight(target) != was:
            raise Changed(str(target))
        else:
            os.replace(made, target)
    except (FileExistsError, FileNotFoundError):
        if not os.path.lexists(made):
            raise
        raise Changed(str(target)) from None


def like(mode: int, executable: bool) -> int:
    """The mode of a file, but whether it can be executed, which is all git knows of one."""
    return mode & 0o666 | ((mode & 0o444) >> 2 if executable else 0)


def entries(paths: list) -> bytes:
    return "\0".join([*paths, ""]).encode(errors="surrogateescape")


class Files:
    """The files of one run: its directory, its /tmp and its repository."""

    def __init__(self, run):
        self.run, self.head, self.store, self.work, self.tmp = run, run.head, run.path / "files.git", Path(run.head["files"]), run.path / "tmp"
        self.everywhere = self.tracked = None  # see `ignore` and `forced`
        try:
            made = (self.store / "info/attributes").read_text() == RAW
        except OSError:
            made = False
        if not made:  # written last, so a store only half made is made again
            self.git("init", "-q", "--bare", str(self.store), work=None)
            (self.store / "info").mkdir(exist_ok=True)
            write(self.store / "info/attributes", RAW)

    def repo(self):
        """(own, common) as `git_dirs` gives them, or None."""
        return git_dirs(self.work)

    def git(self, *args, work="work", index="index", input=None, ok=(0,)) -> bytes:
        env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
        env.update(PLAIN, GIT_DIR=str(self.store), GIT_OBJECT_DIRECTORY=str(objects()), GIT_INDEX_FILE=str(self.store / index), LC_ALL="C")
        if work:
            env["GIT_WORK_TREE"] = str(self.work if work == "work" else work)
        run = subprocess.run(["git", "-c", "core.autocrlf=false", "-c", "core.quotePath=false", "-c", "gc.auto=0", "-c", "maintenance.auto=false", "-c", f"core.excludesFile={self.excluded(index)}", *args],
                             cwd=env.get("GIT_WORK_TREE", "/"), env=env, input=input, capture_output=True, pass_fds=HOLDS.get())
        if run.returncode not in ok:
            raise LabError(f"git {args[0]} failed on {self.work}: {run.stderr.decode(errors='replace').strip()[-1000:]}")
        return run.stdout

    def excluded(self, index: str) -> str:
        """What is ignored besides what the .gitignore files in the directory say. Nothing is in the run's /tmp."""
        return str(self.store / "exclude") if index == "index" else os.devnull

    def ignore(self):
        """Write that down: the user's own list and the repository's."""
        dirs, text = self.repo(), ""
        if self.everywhere is None:
            env = {**{k: v for k, v in os.environ.items() if not k.startswith("GIT_") or k.startswith("GIT_CONFIG")}, **({"GIT_DIR": str(dirs[0])} if dirs else {})}
            named = subprocess.run(["git", "config", "--path", "--get", "core.excludesFile"], cwd="/", env=env, capture_output=True).stdout.rstrip(b"\n")
            self.everywhere = Path(os.fsdecode(named) or Path(os.environ.get("XDG_CONFIG_HOME") or Path.home() / ".config", "git/ignore"))
        for path in (self.everywhere, *([dirs[1] / "info/exclude"] if dirs else ())):
            try:
                text += path.read_text(errors="surrogateescape") + "\n"
            except OSError:
                pass  # most have none
        if home().is_relative_to(self.work):  # a run in the home directory must not snapshot its own snapshots
            text += f"/{home().relative_to(self.work)}\n"
        if not (self.store / "exclude").exists() or (self.store / "exclude").read_text(errors="surrogateescape") != text:
            write(self.store / "exclude", text)

    def never(self) -> list:
        """The lab's own files, in a home directory. `ignore` says so too, but a .gitignore can take that back."""
        return [f":(exclude,top,literal){home().relative_to(self.work)}"] if home().is_relative_to(self.work) and home() != self.work else []

    def tracks(self, folder: Path) -> bool:
        """Whether the project's git has any file of that folder."""
        env = {**{k: v for k, v in os.environ.items() if not k.startswith("GIT_")}, "GIT_DIR": str(self.repo()[0]), "GIT_WORK_TREE": str(self.work)}
        return bool(subprocess.run(["git", "ls-files", "--", str(folder)], cwd=self.work, env=env, capture_output=True).stdout)

    def forced(self):
        """Add the files the project tracks though they are ignored: a dist/ that is committed, what was added with `git add -f`."""
        dirs = self.repo()
        try:
            was = os.stat(dirs[0] / "index")
        except (OSError, TypeError):
            return
        if not self.tracked or self.tracked[0] != (was.st_ino, was.st_mtime_ns, was.st_size):
            env = {**{k: v for k, v in os.environ.items() if not k.startswith("GIT_")}, "GIT_DIR": str(dirs[0]), "GIT_WORK_TREE": str(dirs[0])}
            listed = subprocess.run(["git", "ls-files", "-z"], cwd=dirs[0], env=env, capture_output=True).stdout.decode(errors="surrogateescape").split("\0")[:-1]
            self.tracked = (was.st_ino, was.st_mtime_ns, was.st_size), set(listed)
        missing, here, laid = self.tracked[1] - set(self.git("ls-files", "-z").decode(errors="surrogateescape").split("\0")), [], []
        for path in sorted(missing):
            layer = next((layer for layer in self.head.get("layers", ()) if path.startswith(layer["path"] + "/")), None)
            place = self.work / path if not layer else through(layer, path.removeprefix(layer["path"] + "/"))
            if place and (place.is_symlink() or place.is_file()) and (layer or place.parent.resolve() == self.work.resolve() / os.path.dirname(path)):
                (laid if layer else here).append((path, place))
        if here:
            self.git("--literal-pathspecs", "add", "-f", "--ignore-errors", "--pathspec-from-file=-", "--pathspec-file-nul", input=entries([path for path, _ in here]), ok=(0, 1, 128))
        self.enter(laid, "index")  # in an ignored folder of a fork, which is mounted there and not in the directory

    def enter(self, found: list, index: str):
        """Put files in an index, given as (path, where it is), whatever git would say of the folder they are in."""
        lines = []
        for path, place in found:
            data = os.fsencode(os.readlink(place)) if place.is_symlink() else place.read_bytes()
            id = self.git("hash-object", "-w", "--stdin", work=None, input=data).decode().strip()
            lines.append(f"{'120000' if place.is_symlink() else '100755' if os.access(place, os.X_OK) else '100644'} {id}\t{path}")
        if lines:
            self.git("update-index", "-z", "--index-info", work=None, index=index, input=entries(lines))

    def pick(self, root: Path, names: list, onto="") -> str:
        """A tree of the files with these names in a folder, and of those in the tree `onto`."""
        index = f"index-pick-{os.getpid()}-{threading.get_ident()}"
        self.git("read-tree", onto or "--empty", work=None, index=index)
        self.enter([(name, root / name) for name in names if mode_of(root / name) is not None or (root / name).is_symlink()], index)
        tree = self.git("write-tree", work=None, index=index).decode().strip()
        (self.store / index).unlink()
        return tree

    def too_big(self) -> bool:
        """Whether the tree is too large to snapshot, found without reading any file and stopping at the limit."""
        self.ignore()
        env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
        env.update(GIT_DIR=str(self.store), GIT_WORK_TREE=str(self.work))
        listing = subprocess.Popen(["git", "-c", f"core.excludesFile={self.excluded('index')}", "ls-files", "-z", "--others", "--exclude-standard", "--", ".", *self.never()], cwd=self.work, env=env,
                                   stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        count, size, rest = 0, 0, b""
        while count <= LIMIT and size <= HEAVY and (chunk := listing.stdout.read(1 << 16)):
            *paths, rest = (rest + chunk).split(b"\0")
            count += len(paths)
            for path in paths:
                try:
                    size += os.lstat(os.path.join(os.fsencode(self.work), path)).st_size
                except OSError:
                    pass  # it was removed just now
        listing.stdout.close()
        listing.kill()
        listing.wait()
        return count > LIMIT or size > HEAVY

    def worktrees(self) -> list:
        """The folders of this fork that are other worktrees of its repository. They name it by a path that is the original's to a git outside
        of its mounts, which takes them for folders of the project with a stray .git in them."""
        dirs, out = self.head.get("parent") and self.repo(), []
        if not dirs:
            return out
        place = str(dirs[1] / "worktrees")
        for folder in (place, *(layer["upper"] for layer in self.head.get("layers", ()) if layer["path"] == place)):
            for entry in os.scandir(folder) if os.path.isdir(folder) else ():
                try:
                    work = Path(entry.path, "gitdir").read_text().strip().removesuffix("/.git")
                except OSError:
                    continue
                if Path(work).is_relative_to(self.head["top"]) and (self.work / (path := os.path.relpath(work, self.head["top"])) / ".git").is_file():
                    out.append(path)
        return sorted(out)

    def reread(self, index: str):
        """Have git read again what changed in the second of the last save. It compares times to the second, so a file written since, in that same
        second, is the old one to it if the size is the same and the time of the content was put back, as `tar x` and `touch -r` do."""
        try:
            last = int((self.store / index).stat().st_mtime)
        except FileNotFoundError:
            return
        listed = self.git("ls-files", "-s", "--debug", "-z", work=None, index=index)
        late = [entry for entry, changed in re.findall(rb"(\d{6} [0-9a-f]+ \d\t[^\0]+)\0  ctime: (\d+):.*(?:\n  .*)*\n?", listed) if int(changed) >= last]
        if late:  # put in anew without the times
            self.git("update-index", "-z", "--index-info", work=None, index=index, input=b"\0".join([*late, b""]))

    def tree(self, work: Path, index: str) -> str:
        try:
            if work.is_dir():
                self.add(work, index)
        except (LabError, OSError):
            if work.is_dir():
                raise
        if not work.is_dir():  # the run deleted it, or somebody did while git was at work in it
            self.git("read-tree", "--empty", work=None, index=index)
        return self.git("write-tree", work=None, index=index).decode().strip()

    def add(self, work: Path, index: str):
        """Bring an index up to what is in a directory."""
        self.reread(index)
        others = []
        if index == "index":
            self.ignore()
            others = [f":(exclude,top,literal){path}" for path in self.worktrees()]
            others += self.never()
        # Exit 1 is a file git cannot read or a nested repository with no commit: the rest is still added.
        self.git("add", "-A", "--ignore-errors", ".", f":(exclude,top){STAGE}", *others, work=work, index=index, ok=(0, 1, 128))
        if index == "index":
            self.forced()

    @contextmanager
    def saving(self):
        with open(self.store / "saving", "w") as lock:  # a run and the copies being made of it may save at once
            with hold(lock.fileno()):
                for name in ("index.lock", "index-tmp.lock"):  # of a git that was killed: whoever made it had the lock we have now
                    (self.store / name).unlink(missing_ok=True)
                yield

    def save(self) -> dict:
        with self.saving():
            return self.snapshot()

    def indexed(self) -> dict:
        """What its indexes take to be stored already, which the next `add` won't store again. No log has it if the save was only to compare."""
        with self.saving():
            return {name: self.git("write-tree", work=None, index=name).decode().strip() for name in ("index", "index-tmp") if (self.store / name).exists()}

    def snapshot(self) -> dict:
        snap = {"tree": self.tree(self.work, "index"), "tmp": self.tree(self.tmp, "index-tmp")}
        if self.repo():
            snap["git"] = self.stored()
        if "named" in (self.head.get("start") or {}):
            snap["named"] = self.pick(self.tmp, named(self.head))
        return snap

    def stored(self):
        """The id of the repository as it is now, None if there is none."""
        return self.git("hash-object", "-w", "--stdin", work=None, input=self.pack(*dirs)).decode().strip() if (dirs := self.repo()) else None

    def pack(self, own: Path, common: Path) -> bytes:
        """A repository without its objects, as a tar with nothing in it that varies between two equal ones."""
        paths, head = {}, None
        if own != common and (common / "reftable").is_dir():  # tables of refs can't be laid over each other as files can, so its HEAD goes in words
            head = git(own, "symbolic-ref", "-q", "HEAD", ok=(0, 1)).strip() or git(own, "rev-parse", "HEAD").strip()
        for root in dict.fromkeys((common, own)):
            for folder, names, files in os.walk(root):
                rel = os.path.relpath(folder, root)
                names[:] = sorted(n for n in names if rel != "." or n not in SKIP and not (head and root == own and n == "reftable"))
                for name in files:
                    path = os.path.normpath(os.path.join(rel, name))
                    # A merge the main checkout is in the middle of is not this worktree's.
                    if not name.endswith(".lock") and name not in ("commondir", "gitdir") and (root == own or shared(path)):
                        paths[path] = os.path.join(folder, name)
        paths.update({f"hooks/{hook.relative_to(common / 'hooks')}": str(hook) for hook in (common / "hooks").rglob("*") if hook.is_file() and hook.suffix != ".sample"})
        out = io.BytesIO()
        with tarfile.open(fileobj=out, mode="w") as tar:
            if head:
                info = tarfile.TarInfo(ITS_HEAD)
                info.size = len(head)
                tar.addfile(info, io.BytesIO(head.encode()))
            for name in sorted(paths):
                try:
                    data = Path(paths[name]).read_bytes()
                except OSError:
                    continue  # git replaced it under us
                if name in CONFIGS:
                    data = self.original(name, data)
                info = tarfile.TarInfo(name)
                info.size = len(data)
                if name.startswith("hooks/") and os.access(paths[name], os.X_OK):
                    info.mode = 0o755
                tar.addfile(info, io.BytesIO(data))
        return out.getvalue()

    def unpack(self, snap: dict, into: Path):
        """What `pack` made: plain files and nothing else. Older Pythons have no `extractall` that is safe, and this is all of it that is needed."""
        with tarfile.open(fileobj=io.BytesIO(self.git("cat-file", "blob", snap["git"], work=None))) as tar:
            for info in tar:
                path = into / info.name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(tar.extractfile(info).read())
                if info.mode & 0o100:
                    path.chmod(path.stat().st_mode | 0o111)
        if (into / ITS_HEAD).exists():
            head = (into / ITS_HEAD).read_text()
            (into / ITS_HEAD).unlink()
            for folder in ("objects", "refs"):
                (into / folder).mkdir(exist_ok=True)
            git(into, *(("symbolic-ref", "HEAD", head) if head.startswith("refs/") else ("update-ref", "--no-deref", "HEAD", head)), objects=[self.repo()[1] / "objects"])

    def settle(self, name: str, data: bytes) -> bytes:
        """A file of settings for the .git of this fork, which has to be of the files beside it. A submodule's says where those are by a path from
        its place in the .git above it, which from here is somebody else's folder, and a worktree's repository may be a bare one. What was
        changed is written down for `original`, which undoes it."""
        with self.config(data) as copy:
            was = {key: found for key, value in OURS.items() if (found := self.setting(copy, key)) and found != value}
            for key in was:
                self.git("config", "--file", str(copy), key, OURS[key], work=None)  # in its place in the file, so that it can be put back there
            made = copy.read_bytes()
        if was:
            write(self.store / f"was-{name}", data.decode(errors="surrogateescape"))
        kept = {key: change for key, change in self.head.get("settled", {}).items() if key != name}
        self.run.update(settled={**kept, **({name: {"sha": hashlib.sha256(made).hexdigest(), "was": was}} if was else {})})
        return made

    def original(self, name: str, data: bytes) -> bytes:
        """A file of settings of this fork without what `settle` did to it, which is not a change that the fork made."""
        change = self.head.get("settled", {}).get(name)
        if not change:
            return data
        if hashlib.sha256(data).hexdigest() == change["sha"]:
            return (self.store / f"was-{name}").read_bytes()
        with self.config(data) as copy:
            for key, value in change["was"].items():
                if self.setting(copy, key) == OURS[key]:
                    self.git("config", "--file", str(copy), key, value, work=None)
            return copy.read_bytes()

    @contextmanager
    def config(self, data: bytes, name="config"):
        copy = self.store / f"{name}-{os.getpid()}-{threading.get_ident()}"
        copy.write_bytes(data)
        try:
            yield copy
        finally:
            copy.unlink()

    def setting(self, file: Path, key: str) -> str:
        return self.git("config", "--file", str(file), "--get", key, work=None, ok=(0, 1)).decode(errors="surrogateescape").removesuffix("\n")

    def way_to(self, snap: dict) -> str:
        """A command that writes out the files of a snapshot, for when it can't be forked."""
        return f"GIT_OBJECT_DIRECTORY={shlex.quote(str(objects()))} git --git-dir={shlex.quote(str(self.store))} archive {snap['tree']} | tar -x -C DIR"

    def restore(self, snap: dict, now: dict, dest):
        """Write a snapshot of this run into the empty directories of another. `now` is a snapshot of this run as it is.

        A file that is the same as the one here now keeps its time and mode: the ignored build folders a fork gets are from now
        too, and `make` would rebuild everything if its sources looked newer.
        """
        work, tmp = dest.path / "files", dest.path / "tmp"
        for part, live, into in (("tree", self.work, work), ("tmp", self.tmp, tmp)):
            into.mkdir(parents=True, exist_ok=True)
            index = f"index-restore-{os.getpid()}-{dest.id}-{part}"
            self.git("read-tree", snap[part], work=into, index=index)
            self.git("checkout-index", "-a", "-f", work=into, index=index)
            (self.store / index).unlink()
            self.dress(snap[part], now[part], live, into)
            for path in self.loose(part)[1]:  # git has no empty directories
                if not os.path.lexists(into / path):
                    (into / path).mkdir(parents=True, exist_ok=True)
        if "git" not in snap:
            return
        own, common = self.repo()
        dot = work / ".git"
        self.unpack(snap, dot)
        (dot / "objects/info").mkdir(parents=True, exist_ok=True)
        (dot / "refs").mkdir(exist_ok=True)
        (dot / "hooks").mkdir(exist_ok=True)
        for name in CONFIGS:
            if (dot / name).is_file():
                (dot / name).write_bytes(Files(dest).settle(name, (dot / name).read_bytes()))
        # Its index has the times of the original's files, and `git sparse-checkout` and `git diff-files` take any other time for an edit. Our own
        # git compares the files as they are, with none of the filters the run may have set. What it can't do, `git status` does in the fork.
        self.git("update-index", "-q", "--refresh", work=work, index=dot / "index", ok=(0, 1, 128))
        # The original's objects are mounted beside the fork: inside the box, their own path shows the fork's. Outside it is the other way
        # around. The oldest come first: git follows each to those it names in turn, and gives up at five deep, but not for one it has.
        (dest.path / "objects").mkdir()
        lent = common / "objects/info/alternates"
        lent = [os.path.join(common / "objects", line) for line in lent.read_text().splitlines()] if lent.exists() else []
        if not common.is_relative_to(TMP) or any(map(common.is_relative_to, (home(), dest.head["top"]))):  # git complains of one that isn't there, as in a /tmp of its own
            lent.append(str(common / "objects"))
        write(dot / "objects/info/alternates", "".join(f"{path}\n" for path in dict.fromkeys([*lent, str(dest.path / "objects")])))

    def dress(self, tree: str, now: str, live: Path, into: Path):
        changed = {path for _, path in self.changes(tree, now)}
        stirred = {os.path.dirname(path) for path in changed}
        folders = set()
        for path in self.git("ls-tree", "-r", "-z", "--name-only", tree, work=None).decode(errors="surrogateescape").split("\0")[:-1]:
            folder = os.path.dirname(path)
            while folder and folder not in folders:
                folders.add(folder)
                folder = os.path.dirname(folder)
            try:
                was, made = os.lstat(live / path), os.lstat(into / path)
                if stat.S_ISREG(was.st_mode) and stat.S_ISREG(made.st_mode):  # what was private stays private
                    os.chmod(into / path, like(was.st_mode, made.st_mode & 0o100) if path in changed else stat.S_IMODE(was.st_mode))
                if path not in changed:
                    os.utime(into / path, ns=(was.st_atime_ns, was.st_mtime_ns), follow_symlinks=False)
            except OSError:
                pass  # it is gone by now
        for folder in sorted(folders - stirred, reverse=True):
            try:
                was = os.stat(live / folder)
                os.utime(into / folder, ns=(was.st_atime_ns, was.st_mtime_ns))
            except OSError:
                pass

    def seed(self, snap: dict):
        """Start a fork's indexes from the snapshot it is made of. Git goes on following a file that is ignored by now only because its index
        has it, and with an empty one the fork would seem to have deleted it. What is mounted from the parent is followed by nobody."""
        for part, root, index in (("tree", self.work, "index"), ("tmp", self.tmp, "index-tmp")):
            self.git("read-tree", snap[part], work=root, index=index)
            laid = [os.path.relpath(root / layer["path"], root) for layer in self.head["layers"]]
            laid = tuple(path + "/" for path in laid if not path.startswith("../"))
            paths = [path for path in self.git("ls-files", "-z", work=root, index=index).decode(errors="surrogateescape").split("\0")[:-1] if f"{path}/".startswith(laid)]
            if paths:
                self.git("update-index", "-z", "--force-remove", "--stdin", work=root, index=index, input="\0".join([*paths, ""]).encode(errors="surrogateescape"))

    def ignored(self, part="tree") -> list:
        """Ignored paths in the live directory or /tmp, whole folders where one is ignored itself."""
        names, whose = lambda out: out.decode(errors="surrogateescape").split("\0")[:-1], self.whose(part)
        found = [p for p in names(self.git("ls-files", "-z", "--others", "--ignored", "--exclude-standard", "--directory", **whose)) if not p.startswith(".git/")]
        out, folders = [p for p in found if not p.endswith("/")], [p for p in found if p.endswith("/")]
        while folders:  # git also gives a folder with nothing in it but ignored files, and what a fork adds to that is not ignored
            whole = set(names(self.git("check-ignore", "-z", "--stdin", "--no-index", **whose, input=entries(folders), ok=(0, 1))))
            out += whole
            inside = [(f"{p}{entry.name}", entry.is_dir(follow_symlinks=False)) for p in folders if p not in whole for entry in os.scandir(whose["work"] / p)]
            files = [path for path, is_folder in inside if not is_folder]
            out += names(self.git("check-ignore", "-z", "--stdin", "--no-index", **whose, input=entries(files), ok=(0, 1))) if files else []
            folders = [f"{path}/" for path, is_folder in inside if is_folder]
        return out

    def whose(self, part: str) -> dict:
        return {"work": self.work, "index": "index"} if part == "tree" else {"work": self.tmp, "index": "index-tmp"}

    def loose(self, part="tree") -> tuple:
        """As of the last snapshot: the repositories inside the directory (or the /tmp), its empty folders, and the .git of each folder that
        became a repository since the first one. The files of those are still in the snapshots."""
        inner, above, whose = self.worktrees() if part == "tree" else [], set(), self.whose(part)
        root = whose["work"]
        for entry in self.git("ls-files", "-s", "-z", **whose).decode(errors="surrogateescape").split("\0"):
            what, _, path = entry.partition("\t")
            if what.startswith("160000"):
                inner.append(path)
            folder = os.path.dirname(path)
            while folder and folder not in above:
                above.add(folder)
                folder = os.path.dirname(folder)
        others = self.git("ls-files", "-z", "--others", "--exclude-standard", "--directory", **whose).decode(errors="surrogateescape").split("\0")
        folders = [p.rstrip("/") for p in others if p.endswith("/") and p != ".git/"]
        fresh = [p for p in folders if os.path.lexists(root / p / ".git")]  # one without a commit
        became = sorted(f"{p}/.git" for p in above if os.path.lexists(root / p / ".git"))
        return sorted({*inner, *fresh}), [p for p in folders if p not in fresh], became + ([".git"] if part == "tmp" and os.path.lexists(root / ".git") else [])

    def diff(self, old: str, new: str) -> dict:
        """path -> (status, new mode, new id) for every file that differs between two trees. Repositories inside are left out."""
        out = self.git("diff-tree", "-r", "-z", "--raw", "--no-renames", old, new, work=None).decode(errors="surrogateescape").split("\0")
        found, inner = {}, []
        for what, path in zip(out[::2], out[1::2]):
            before, after, _, id, status = what[1:].split()
            if "160000" in (before, after):
                inner.append(path + "/")
            else:
                found[path] = (status, after, id)
        return {path: what for path, what in found.items() if not path.startswith(tuple(inner))} if inner else found

    def changes(self, old: str, new: str) -> list:
        return [(status, path) for path, (status, _, _) in self.diff(old, new).items()]

    def patch(self, old: str, new: str, *options) -> str:
        return self.git("diff-tree", *(options or ("-p",)), "--no-renames", "--no-ext-diff", old, new, work=None).decode(errors="replace")

    def unsaved(self, part: str) -> set:
        """The files that are not as the last snapshot has them: git could not read them, or they were just written to."""
        if part == "named":
            return set()
        found = self.git("diff-files", "-z", "--name-only", "--ignore-submodules=all", **self.whose(part)).decode(errors="surrogateescape").split("\0")[:-1]
        laid = tuple(layer["path"] + "/" for layer in self.head.get("layers", ()))  # mounted there while it runs, see `forced`
        return {path for path in found if part != "tree" or not path.startswith(laid)}

    def unread(self) -> list:
        """The files the last snapshot does not have, or has otherwise: git may not read them, or they were written to since."""
        others = self.git("ls-files", "-z", "--others", "--exclude-standard").decode(errors="surrogateescape").split("\0")[:-1]
        inner = tuple(f"{path}/" for path in self.worktrees())
        return sorted({path for path in others if not path.endswith("/") and not path.startswith(inner)} | self.unsaved("tree"))

    def in_the_way(self, root: Path, todo: dict) -> tuple:
        """What writing `todo` would destroy that no snapshot has: ignored files, and folders or files where the other should go. And the
        ignored files that are there already, just as `todo` would make them."""
        gone, out, there = {path for path, what in todo.items() if what[0] == "D"}, [], []
        for path, (status, mode, id) in todo.items():
            if status == "D":
                continue
            other = next((str(above) for above in reversed(Path(path).parents[:-1]) if os.path.lexists(root / above) and ((root / above).is_symlink() or not (root / above).is_dir())), None)
            if other:  # not a folder, so what seems to be below it is somewhere else
                out += [other] if other not in gone else []
                continue
            target = root / path
            if target.is_symlink() or target.is_file():
                if status == "A":  # there, but not in the snapshot, so ignored, or not ours to read
                    try:
                        data = os.fsencode(os.readlink(target)) if target.is_symlink() else target.read_bytes()
                    except OSError:
                        data = None
                    same = data is not None and target.is_symlink() == (mode == "120000") and hashlib.sha1(b"blob %d\0" % len(data) + data).hexdigest() == id
                    (there if same else out).append(path)
            elif target.is_dir():
                for folder, _, files in os.walk(target):
                    out += [p for p in (os.path.relpath(os.path.join(folder, f), root) for f in files) if p not in gone]
        return sorted(set(out)), there

    def stage_of(self, root: Path) -> str:
        """The name of the folder in `root` where new files are prepared. The real /tmp is where others may have one too."""
        return STAGE if root in (self.work, self.tmp) else f"{STAGE}-{hashlib.sha1(os.fsencode(self.work)).hexdigest()[:12]}"

    def staging(self, root: Path) -> Path:
        """That folder. Git doesn't show it, in case we are killed and it stays."""
        place = root / self.stage_of(root)
        place.mkdir(mode=0o700, exist_ok=True)
        if place.is_symlink() or not self.made(place):
            raise LabError(f"{place} is not the lab's, and that is where it prepares files; move it away")
        if not (place / ".gitignore").exists():
            making = self.repo()[0] / MAKING if root == self.work and self.repo() else place  # written there first, or git shows it while it is empty
            making.mkdir(exist_ok=True)
            (making / ".gitignore").write_text("*\n")
            try:
                os.replace(making / ".gitignore", place / ".gitignore")
            except OSError as error:
                if error.errno != errno.EXDEV:
                    raise
                (place / ".gitignore").write_text("*\n")
        return place

    @staticmethod
    def made(place: Path) -> bool:
        """Whether a folder of that name is one of ours."""
        try:
            return os.lstat(place).st_uid == os.getuid() and (not (held := os.listdir(place)) or ".gitignore" in held and (place / ".gitignore").read_bytes() in (b"*\n", b""))
        except OSError:
            return False

    def stage(self, root: Path, todo: dict, tree: str, mode=lambda path: None):
        """Write the new files of `todo`, as `diff` gives it, into a folder beside the old ones. A disk that fills up does it here.

        A file there keeps its mode, and one that is new gets what `mode` says, if anything.
        """
        kept = [path for path, what in todo.items() if what[0] != "D"]
        if not kept:
            return
        index, place = f"index-stage-{os.getpid()}", self.staging(root) / "new"
        self.git("read-tree", tree, work=root, index=index)
        self.git("checkout-index", "-f", "-z", "--stdin", f"--prefix={place.relative_to(root)}/", work=root, index=index, input="\0".join(kept).encode(errors="surrogateescape"))
        (self.store / index).unlink()
        for path in kept:
            if todo[path][1] in ("100644", "100755"):
                was = mode_of(there) if (there := under(root, path)) else None
                was = mode(path) if was is None else was
                if was is not None:
                    os.chmod(place / path, like(was, todo[path][1] == "100755"))

    def follow(self, part: str, todo: dict):
        """Have the next snapshots of the directory look at what `todo` writes, though git may ignore it there. It is in the index before it is on the
        disk, so a kill in between makes no difference."""
        lines = [f"{mode} {id}\t{path}" for path, (status, mode, id) in todo.items() if status != "D"]
        if lines and part != "named":
            with self.saving():
                self.git("update-index", "-z", "--index-info", **self.whose(part), input=entries(lines))

    def adopt(self, root: Path, todo: dict, seen: dict):
        """Put what `stage` prepared in place and delete what goes. Every file is the old one or the new one, whole, at any moment.

        `seen` has what `sight` said of each before. One that somebody has written to since is left as they made it, and raises `Changed`.
        """
        for n, path in enumerate(path for path, what in todo.items() if what[0] == "D"):
            target = root / path
            if not seen[path] or not os.path.lexists(target):
                continue
            gone = self.staging(root) / f"gone-{n}"
            try:
                os.rename(target, gone)
            except OSError as error:
                if error.errno != errno.EXDEV:  # something else is mounted there
                    raise
                gone = target.with_name(f"{STAGE}-{target.name}")
                os.rename(target, gone)
            if sight(gone) != seen[path]:
                if not exchange(gone, target, False) and not os.path.lexists(target):
                    os.rename(gone, target)
                raise Changed(str(target))
            gone.unlink()
            for folder in target.parents:
                if root == TMP or folder == root or not folder.is_dir() or any(folder.iterdir()):  # an empty folder in the real /tmp may be somebody's
                    break
                folder.rmdir()
        for path in [path for path, what in todo.items() if what[0] != "D"]:
            target, made = root / path, root / self.stage_of(root) / "new" / path
            if target.is_dir() and not target.is_symlink():
                for folder, _, files in os.walk(target, topdown=False):  # only empty folders are left in it, see in_the_way
                    if files:
                        raise Changed(os.path.join(folder, files[0]))
                    os.rmdir(folder)
            target.parent.mkdir(parents=True, exist_ok=True)
            try:
                swap(made, target, seen[path])
            except OSError as error:
                if error.errno == errno.EBUSY:  # the file itself is: a path in /tmp that the run we are in was given
                    if sight(target) != seen[path]:
                        raise Changed(str(target)) from None
                    shutil.copyfile(made, target)
                    continue
                if error.errno != errno.EXDEV:  # something else is mounted there
                    raise
                near = target.with_name(f"{STAGE}-{target.name}")
                shutil.copy2(made, near, follow_symlinks=False)
                try:
                    swap(near, target, seen[path])
                finally:
                    near.unlink(missing_ok=True)

    def unstage(self):
        for root in {self.work, self.tmp, TMP}:
            place = root / self.stage_of(root)
            if place.is_symlink() or not place.is_dir() or not self.made(place):
                continue
            for name in os.listdir(place):
                if name != ".gitignore":  # last, or git shows the others when we are killed here
                    path = place / name
                    shutil.rmtree(path, ignore_errors=True) if path.is_dir() and not path.is_symlink() else path.unlink(missing_ok=True)
            shutil.rmtree(place, ignore_errors=True)
        for root in {*(self.repo() or ())}:
            shutil.rmtree(root / MAKING, ignore_errors=True)
