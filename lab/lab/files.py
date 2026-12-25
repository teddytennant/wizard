"""Snapshots of a run's directory, one per step, in a git object store that all runs share.

Git is only the storage: it dedupes, across runs too, and its index makes the second `add` of a big tree cheap. The project's own `.git` is
saved beside the tree (everything but the objects, which a fork borrows), so `git log`, the branch and the staged changes are
as they were at that step.

Ignored files (target/, node_modules/, .venv/) and repositories inside this one are not in the snapshots. A fork gets the ones
there now, copy-on-write.
"""
import errno
import fcntl
import hashlib
import io
import os
import shutil
import stat
import subprocess
import tarfile
from contextlib import contextmanager
from contextvars import ContextVar
from pathlib import Path

from .store import LabError, home, unlock, write

LIMIT, HEAVY = 200_000, 4 << 30  # files and bytes; past this a snapshot per step costs more than it is worth
SKIP = ("objects", "worktrees", "modules", "lfs", "hooks")
SHARED = ("refs/", "logs/refs/", "packed-refs", "reftable/", "config", "info/", "description")  # in a worktree, the main repository's
RAW = "* -text -filter -ident -working-tree-encoding\n"  # the bytes on disk, whatever the project's .gitattributes make of them


HOLDS = ContextVar("holds", default=())  # this thread's open locks. Its gits share them, so they last until git is done even if we are killed
STAGE = ".lab-apply"  # where `apply` prepares files, in the directory they are for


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


def git_dirs(work: Path, up=True):
    """The directory with this checkout's HEAD and index, and the one with its objects, which differ in a worktree. With `up`,
    also a repository that `work` is somewhere inside of."""
    for folder in (work, *work.parents) if up else (work,):
        dot = folder / ".git"
        try:
            if dot.is_file():
                own = (folder / dot.read_text().split("gitdir:", 1)[1].strip()).resolve()
                common = own / "commondir"
                return own, ((own / common.read_text().strip()).resolve() if common.exists() else own)
            if (dot / "HEAD").is_file():
                return dot, dot
        except (OSError, IndexError):
            continue
    return None


def objects() -> Path:
    path = home() / "objects"
    path.mkdir(parents=True, exist_ok=True)
    return path


def prune(kept: list) -> int:
    """Delete the objects the runs in `kept` don't need, but for the last hour's, which a run may not have written down yet.

    Gives the bytes freed.
    """
    ids = sorted({id for run in kept for snap in (*run.snaps(), run.head["snapshots"] and Files(run).indexed()) if snap for id in snap.values()})
    store = home() / "prune.git"
    env = {**{k: v for k, v in os.environ.items() if not k.startswith("GIT_")}, "GIT_DIR": str(store), "GIT_OBJECT_DIRECTORY": str(objects())}

    def git(*args) -> str:
        ran = subprocess.run(["git", *args], cwd="/", env=env, capture_output=True, text=True)
        if ran.returncode:
            raise LabError(f"could not clear {objects()}: git {args[0]} failed: {ran.stderr.strip()[-1000:]}")
        return ran.stdout

    def size() -> int:
        return sum(int(line.split()[1]) for line in git("count-objects", "-v").splitlines() if line.startswith("size")) * 1024
    git("init", "-q", "--bare", str(store))
    write(store / "packed-refs", "".join(f"{id} refs/keep/{n:07}\n" for n, id in enumerate(ids)))
    before = size()
    git("prune", "--expire=1.hour.ago")
    return before - size()


def mode_of(path: Path):
    """The mode of a regular file, None for anything else."""
    try:
        mode = os.lstat(path).st_mode
    except OSError:
        return None
    return stat.S_IMODE(mode) if stat.S_ISREG(mode) else None


def like(mode: int, executable: bool) -> int:
    """The mode of a file, but whether it can be executed, which is all git knows of one."""
    return mode & 0o666 | ((mode & 0o444) >> 2 if executable else 0)


class Files:
    """The files of one run: its directory, its /tmp and its repository."""

    def __init__(self, run):
        self.head, self.store, self.work, self.tmp = run.head, run.path / "files.git", Path(run.head["files"]), run.path / "tmp"
        if not (self.store / "info/attributes").exists():  # written last, so a store only half made is made again
            self.git("init", "-q", "--bare", str(self.store), work=None)
            (self.store / "info").mkdir(exist_ok=True)
            if home().is_relative_to(self.work):  # a run in the home directory must not snapshot its own snapshots
                (self.store / "info/exclude").write_text(f"/{home().relative_to(self.work)}\n")
            write(self.store / "info/attributes", RAW)

    def repo(self):
        """(own, common) as `git_dirs` gives them, or None. A fork has its own copy."""
        if self.head.get("git"):
            return (Path(self.head["git"]),) * 2
        return git_dirs(self.work, up=not self.head.get("parent") and not self.head.get("ceiling"))

    def git(self, *args, work="work", index="index", input=None, ok=(0,)) -> bytes:
        env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
        env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL="/dev/null", GIT_DIR=str(self.store),
                   GIT_OBJECT_DIRECTORY=str(objects()), GIT_INDEX_FILE=str(self.store / index), LC_ALL="C")
        if work:
            env["GIT_WORK_TREE"] = str(self.work if work == "work" else work)
        run = subprocess.run(["git", "-c", "core.autocrlf=false", "-c", "core.quotePath=false", "-c", "gc.auto=0", *args],
                             cwd=env.get("GIT_WORK_TREE", "/"), env=env, input=input, capture_output=True, pass_fds=HOLDS.get())
        if run.returncode not in ok:
            raise LabError(f"git {args[0]} failed on {self.work}: {run.stderr.decode(errors='replace').strip()[-1000:]}")
        return run.stdout

    def too_big(self) -> bool:
        """Whether the tree is too large to snapshot, found without reading any file and stopping at the limit."""
        env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
        env.update(GIT_DIR=str(self.store), GIT_WORK_TREE=str(self.work))
        listing = subprocess.Popen(["git", "ls-files", "-z", "--others", "--exclude-standard"], cwd=self.work, env=env,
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

    def tree(self, work: Path, index: str) -> str:
        # Exit 1 is a file git cannot read or a nested repository with no commit: the rest is still added.
        self.git("add", "-A", "--ignore-errors", ".", f":(exclude,top){STAGE}", work=work, index=index, ok=(0, 1, 128))
        return self.git("write-tree", work=work, index=index).decode().strip()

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
        dirs = self.repo()
        if dirs:
            snap["git"] = self.git("hash-object", "-w", "--stdin", input=self.pack(*dirs)).decode().strip()
        return snap

    def pack(self, own: Path, common: Path) -> bytes:
        """A repository without its objects, as a tar with nothing in it that varies between two equal ones."""
        paths = {}
        for root in dict.fromkeys((common, own)):
            for folder, names, files in os.walk(root):
                rel = os.path.relpath(folder, root)
                names[:] = sorted(n for n in names if rel != "." or n not in SKIP)
                for name in files:
                    path = os.path.normpath(os.path.join(rel, name))
                    # A merge the main checkout is in the middle of is not this worktree's.
                    if not name.endswith(".lock") and name not in ("commondir", "gitdir") and (root == own or path.startswith(SHARED)):
                        paths[path] = os.path.join(folder, name)
        out = io.BytesIO()
        with tarfile.open(fileobj=out, mode="w") as tar:
            for name in sorted(paths):
                try:
                    data = Path(paths[name]).read_bytes()
                except OSError:
                    continue  # git replaced it under us
                info = tarfile.TarInfo(name)
                info.size = len(data)
                tar.addfile(info, io.BytesIO(data))
        return out.getvalue()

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
        for path in self.loose()[1]:  # git has no empty directories
            if not os.path.lexists(work / path):
                (work / path).mkdir(parents=True, exist_ok=True)
        if "git" not in snap:
            return
        own, common = self.repo()
        inside = os.path.lexists(self.work / ".git")
        dot = work / ".git" if inside else dest.path / "git"
        with tarfile.open(fileobj=io.BytesIO(self.git("cat-file", "blob", snap["git"], work=None))) as tar:
            tar.extractall(dot, filter="data")
        (dot / "objects/info").mkdir(parents=True, exist_ok=True)
        (dot / "refs").mkdir(exist_ok=True)
        if own != common:  # a worktree's copy is a repository by itself, and the main one may be bare
            self.git("config", "--file", str(dot / "config"), "core.bare", "false", work=None)
        for hook in (common / "hooks").glob("*") if (common / "hooks").is_dir() else ():
            if hook.is_file() and hook.suffix != ".sample":
                (dot / "hooks").mkdir(exist_ok=True)
                shutil.copy2(hook, dot / "hooks" / hook.name)
        # The original's objects are mounted beside the fork: inside the box, their own path shows the fork's.
        (dest.path / "objects").mkdir()
        lent = common / "objects/info/alternates"
        (dot / "objects/info/alternates").write_text(f"{dest.path / 'objects'}\n" + (lent.read_text() if lent.exists() else ""))
        if not inside:  # the copy goes where the repository is, somewhere above the directory
            dest.update(git=str(dot), git_at=self.head.get("git_at") or str(own))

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

    def ignored(self) -> list:
        """Ignored paths in the live directory, whole folders where everything in one is ignored."""
        out = self.git("ls-files", "-z", "--others", "--ignored", "--exclude-standard", "--directory")
        return [p for p in out.decode(errors="surrogateescape").split("\0") if p and not p.startswith(".git/")]

    def loose(self) -> tuple:
        """As of the last snapshot: the repositories inside the directory, its empty folders, and the .git of each folder that became
        a repository since the first one. The files of those are still in the snapshots."""
        inner, above = [], set()
        for entry in self.git("ls-files", "-s", "-z").decode(errors="surrogateescape").split("\0"):
            what, _, path = entry.partition("\t")
            if what.startswith("160000"):
                inner.append(path)
            folder = os.path.dirname(path)
            while folder and folder not in above:
                above.add(folder)
                folder = os.path.dirname(folder)
        others = self.git("ls-files", "-z", "--others", "--exclude-standard", "--directory").decode(errors="surrogateescape").split("\0")
        folders = [p.rstrip("/") for p in others if p.endswith("/") and p != ".git/"]
        fresh = [p for p in folders if os.path.lexists(self.work / p / ".git")]  # one without a commit
        return inner + fresh, [p for p in folders if p not in fresh], sorted(f"{p}/.git" for p in above if os.path.lexists(self.work / p / ".git"))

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
        root, index = (self.work, "index") if part == "tree" else (self.tmp, "index-tmp")
        return set(self.git("diff-files", "-z", "--name-only", "--ignore-submodules=all", work=root, index=index).decode(errors="surrogateescape").split("\0")[:-1])

    def unread(self) -> list:
        """The files the last snapshot does not have, or has otherwise: git may not read them, or they were written to since."""
        others = self.git("ls-files", "-z", "--others", "--exclude-standard").decode(errors="surrogateescape").split("\0")[:-1]
        return sorted({path for path in others if not path.endswith("/")} | self.unsaved("tree"))

    def in_the_way(self, root: Path, todo: dict) -> list:
        """What writing `todo` would destroy that no snapshot has: ignored files, and folders or files where the other should go."""
        gone, out = {path for path, what in todo.items() if what[0] == "D"}, []
        for path, (status, mode, id) in todo.items():
            if status == "D":
                continue
            target = root / path
            for above in target.relative_to(root).parents:
                if str(above) != "." and os.path.lexists(root / above) and (not (root / above).is_dir() or (root / above).is_symlink()) and str(above) not in gone:
                    out.append(str(above))
            if target.is_symlink() or target.is_file():
                if status == "A":  # there, but not in the snapshot, so ignored, or not ours to read
                    try:
                        data = os.fsencode(os.readlink(target)) if target.is_symlink() else target.read_bytes()
                    except OSError:
                        data = None
                    if data is None or hashlib.sha1(b"blob %d\0" % len(data) + data).hexdigest() != id:
                        out.append(path)
            elif target.is_dir():
                for folder, _, files in os.walk(target):
                    out += [p for p in (os.path.relpath(os.path.join(folder, f), root) for f in files) if p not in gone]
        return sorted(set(out))

    def stage(self, root: Path, todo: dict, tree: str, mode=lambda path: None):
        """Write the new files of `todo`, as `diff` gives it, into a folder beside the old ones. A disk that fills up does it here.

        A file there keeps its mode, and one that is new gets what `mode` says, if anything.
        """
        kept = [path for path, what in todo.items() if what[0] != "D"]
        if not kept:
            return
        index = f"index-stage-{os.getpid()}"
        self.git("read-tree", tree, work=root, index=index)
        self.git("checkout-index", "-f", "-z", "--stdin", f"--prefix={STAGE}/", work=root, index=index, input="\0".join(kept).encode(errors="surrogateescape"))
        (self.store / index).unlink()
        for path in kept:
            if todo[path][1] in ("100644", "100755"):
                was = mode_of(root / path)
                was = mode(path) if was is None else was
                if was is not None:
                    os.chmod(root / STAGE / path, like(was, todo[path][1] == "100755"))

    def adopt(self, root: Path, todo: dict):
        """Put what `stage` prepared in place and delete what goes. Every file is the old one or the new one, whole, at any moment."""
        for path in [path for path, what in todo.items() if what[0] == "D"]:
            target = root / path
            target.unlink(missing_ok=True)
            for folder in target.parents:
                if folder == root or not folder.is_dir() or any(folder.iterdir()):
                    break
                folder.rmdir()
        for path in [path for path, what in todo.items() if what[0] != "D"]:
            target, made = root / path, root / STAGE / path
            if target.is_dir() and not target.is_symlink():
                shutil.rmtree(target)  # only empty folders are left in it, see in_the_way
            target.parent.mkdir(parents=True, exist_ok=True)
            try:
                os.replace(made, target)
            except OSError as error:
                if error.errno != errno.EXDEV:  # something else is mounted there
                    raise
                near = target.with_name(f"{STAGE}-{target.name}")
                shutil.copy2(made, near, follow_symlinks=False)
                os.replace(near, target)

    def unstage(self):
        for root in (self.work, self.tmp):
            shutil.rmtree(root / STAGE, ignore_errors=True)
