"""Snapshots of a run's directory, one per step, in a git object store that all runs share.

Git is only the storage: it dedupes, across runs too, and its index makes the second `add` of a big tree cheap. The project's own `.git` is
saved beside the tree (everything but the objects, which a fork borrows), so `git log`, the branch and the staged changes are
as they were at that step.

Ignored files (target/, node_modules/, .venv/) are not in the snapshots. A fork gets the ones there now, copy-on-write.
"""
import fcntl
import io
import os
import shutil
import subprocess
import tarfile
from pathlib import Path

from .store import LabError, home, write

LIMIT = 200_000  # files; past this a snapshot per step costs more than it is worth
SKIP = ("objects", "worktrees", "modules", "lfs", "hooks")
SHARED = ("refs/", "logs/refs/", "packed-refs", "config", "info/", "description")  # in a worktree, the main repository's


def git_dirs(work: Path):
    """The directory with this checkout's HEAD and index, and the one with its objects, which differ in a worktree."""
    dot = work / ".git"
    if dot.is_file():
        own = (work / dot.read_text().split("gitdir:", 1)[1].strip()).resolve()
        common = own / "commondir"
        return own, ((own / common.read_text().strip()).resolve() if common.exists() else own)
    return (dot, dot) if dot.is_dir() else None


def objects() -> Path:
    path = home() / "objects"
    path.mkdir(parents=True, exist_ok=True)
    return path


def prune(keep: list) -> int:
    """Delete the objects no snapshot in `keep` needs, but for the last hour's, which a run may not have written down yet.

    Gives the bytes freed.
    """
    ids = sorted({id for snap in keep if snap for id in snap.values()})
    store = home() / "prune.git"
    env = {**{k: v for k, v in os.environ.items() if not k.startswith("GIT_")}, "GIT_DIR": str(store), "GIT_OBJECT_DIRECTORY": str(objects())}

    def git(*args) -> str:
        return subprocess.run(["git", *args], cwd="/", env=env, check=True, capture_output=True, text=True).stdout

    def size() -> int:
        return sum(int(line.split()[1]) for line in git("count-objects", "-v").splitlines() if line.startswith("size")) * 1024
    git("init", "-q", "--bare", str(store))
    write(store / "packed-refs", "".join(f"{id} refs/keep/{n:07}\n" for n, id in enumerate(ids)))
    before = size()
    git("prune", "--expire=1.hour.ago")
    return before - size()


class Files:
    def __init__(self, store: Path, work: Path, tmp: Path):
        self.store, self.work, self.tmp = store, work, tmp
        if not store.exists():
            self.git("init", "-q", "--bare", str(store), work=None)
            if store.is_relative_to(work):  # a run in the home directory must not snapshot its own snapshots
                (store / "info/exclude").write_text(f"/{store.parent.parent.parent.relative_to(work)}\n")

    def git(self, *args, work="work", index="index", input=None, ok=(0,)) -> bytes:
        env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
        env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL="/dev/null", GIT_DIR=str(self.store),
                   GIT_OBJECT_DIRECTORY=str(objects()), GIT_INDEX_FILE=str(self.store / index), LC_ALL="C")
        if work:
            env["GIT_WORK_TREE"] = str(self.work if work == "work" else work)
        run = subprocess.run(["git", "-c", "core.autocrlf=false", "-c", "core.quotePath=false", "-c", "gc.auto=0", *args],
                             cwd=env.get("GIT_WORK_TREE", "/"), env=env, input=input, capture_output=True)
        if run.returncode not in ok:
            raise LabError(f"git {args[0]} failed on {self.work}: {run.stderr.decode(errors='replace').strip()[-300:]}")
        return run.stdout

    def too_big(self) -> bool:
        """Whether the tree is too large to snapshot, counted without reading any file and stopping at the limit."""
        env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
        env.update(GIT_DIR=str(self.store), GIT_WORK_TREE=str(self.work))
        listing = subprocess.Popen(["git", "ls-files", "-z", "--others", "--exclude-standard"], cwd=self.work, env=env,
                                   stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        count = 0
        while count <= LIMIT and (chunk := listing.stdout.read(1 << 16)):
            count += chunk.count(0)
        listing.stdout.close()
        listing.kill()
        listing.wait()
        return count > LIMIT

    def tree(self, work: Path, index: str) -> str:
        # Exit 1 is a file git cannot read or a nested repository with no commit: the rest is still added.
        self.git("add", "-A", "--ignore-errors", ".", work=work, index=index, ok=(0, 1, 128))
        return self.git("write-tree", work=work, index=index).decode().strip()

    def save(self) -> dict:
        with open(self.store / "saving", "w") as lock:  # a run and the copies being made of it may save at once
            fcntl.flock(lock, fcntl.LOCK_EX)
            return self.snapshot()

    def snapshot(self) -> dict:
        snap = {"tree": self.tree(self.work, "index"), "tmp": self.tree(self.tmp, "index-tmp")}
        dirs = git_dirs(self.work)
        if dirs:
            snap["git"] = self.git("hash-object", "-w", "--stdin", input=self.pack(*dirs)).decode().strip()
        return snap

    def git_state(self, snap: dict) -> dict:
        """The files of the project's .git in a snapshot, path -> content."""
        if "git" not in snap:
            return {}
        with tarfile.open(fileobj=io.BytesIO(self.git("cat-file", "blob", snap["git"], work=None))) as tar:
            return {m.name: tar.extractfile(m).read() for m in tar}

    def adopt_git(self, old: dict, new: dict, objects: Path = None):
        """Bring the commits, branches and staged changes made between two snapshots into the live .git."""
        dirs, before, after = git_dirs(self.work), self.git_state(old), self.git_state(new)
        if not dirs or before == after:
            return
        own, common = dirs
        for path in objects.rglob("*") if objects else ():
            target = common / "objects" / path.relative_to(objects)
            if path.is_file() and path.parent.name != "info" and not target.exists():
                target.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(path, target)
        # Objects first and refs last, so that no ref names a commit that is not there yet.
        for name in sorted(before.keys() | after.keys(), key=lambda n: (n.startswith("refs/"), n)):
            if before.get(name) != after.get(name):
                target = (common if name.startswith(SHARED) else own) / name
                if name in after:
                    target.parent.mkdir(parents=True, exist_ok=True)
                    temp = target.with_name(target.name + ".lab")
                    temp.write_bytes(after[name])
                    os.replace(temp, target)
                else:
                    target.unlink(missing_ok=True)

    def pack(self, own: Path, common: Path) -> bytes:
        """A repository without its objects, as a tar with nothing in it that varies between two equal ones."""
        paths = {}
        for root in (common, own):
            for folder, names, files in os.walk(root):
                rel = os.path.relpath(folder, root)
                names[:] = sorted(n for n in names if rel != "." or n not in SKIP)
                for name in files:
                    if not name.endswith(".lock") and name not in ("commondir", "gitdir"):
                        paths[os.path.normpath(os.path.join(rel, name))] = os.path.join(folder, name)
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

    def restore(self, snap: dict, work: Path, tmp: Path):
        """Write a snapshot into two empty directories."""
        for tree, dest in ((snap["tree"], work), (snap["tmp"], tmp)):
            dest.mkdir(parents=True, exist_ok=True)
            index = f"index-restore-{os.getpid()}-{dest.parent.name}-{dest.name}"
            self.git("read-tree", tree, work=dest, index=index)
            self.git("checkout-index", "-a", "-f", work=dest, index=index)
            (self.store / index).unlink()
        if "git" in snap:
            dot = work / ".git"
            with tarfile.open(fileobj=io.BytesIO(self.git("cat-file", "blob", snap["git"]))) as tar:
                tar.extractall(dot, filter="data")
            (dot / "objects/info").mkdir(parents=True, exist_ok=True)
            (dot / "refs").mkdir(exist_ok=True)
            # The original's objects are mounted beside the fork: inside the box, their own path shows the fork's.
            common = git_dirs(self.work)[1] / "objects"
            (work.parent / "objects").mkdir()
            lent = common / "info/alternates"
            (dot / "objects/info/alternates").write_text(f"{work.parent / 'objects'}\n" + (lent.read_text() if lent.exists() else ""))

    def ignored(self) -> list:
        """Ignored paths in the live directory, whole folders where everything in one is ignored."""
        out = self.git("ls-files", "-z", "--others", "--ignored", "--exclude-standard", "--directory")
        return [p for p in out.decode(errors="surrogateescape").split("\0") if p and not p.startswith(".git/")]

    def changes(self, old: str, new: str) -> list:
        """(status, path) for every file that differs between two trees."""
        out = self.git("diff-tree", "-r", "-z", "--no-renames", "--name-status", old, new, work=None).decode(errors="surrogateescape").split("\0")
        return list(zip(out[::2], out[1::2]))

    def patch(self, old: str, new: str, *options) -> str:
        return self.git("diff-tree", *(options or ("-p",)), "--no-renames", "--no-ext-diff", old, new, work=None).decode(errors="replace")

    def adopt(self, old: str, new: str) -> list:
        """Make the live directory's files that differ between two trees match the second."""
        changes = self.changes(old, new)
        gone = [path for status, path in changes if status == "D"]
        for path in gone:
            target = self.work / path
            target.unlink(missing_ok=True)
            for folder in target.parents:
                if folder == self.work or not folder.is_dir() or any(folder.iterdir()):
                    break
                folder.rmdir()
        kept = "\0".join(path for status, path in changes if status != "D")
        if kept:
            for path in kept.split("\0"):  # a folder that became a file
                if (self.work / path).is_dir() and not (self.work / path).is_symlink():
                    shutil.rmtree(self.work / path)
            index = f"index-adopt-{os.getpid()}"
            self.git("read-tree", new, index=index)
            self.git("checkout-index", "-f", "-z", "--stdin", index=index, input=kept.encode(errors="surrogateescape"))
            (self.store / index).unlink()
        return changes
