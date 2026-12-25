"""Bring what a fork did into the directory it was forked from, and take it back out.

Both are the same three-way merge, of files, branches and staged changes alike: what is `new` goes in where the directory still
has what is `old`, and if it has something else by now nothing is written at all.
"""
import io
import os
import shutil
import subprocess
import tarfile
import tempfile
from contextlib import contextmanager
from pathlib import Path

from .files import HOLDS, SHARED, Files, hold, mode_of
from .store import LabError, Run, runs

PASSING = ("HEAD", "ORIG_HEAD", "FETCH_HEAD", "COMMIT_EDITMSG", "index", "packed-refs", "gc.log", "gc.pid")  # handled below, or of no use to anyone else


class Git:
    """A snapshot of a .git, read by git itself: branches and tags, HEAD, the staged state of every file, and its other files."""

    def __init__(self, files: Files, snap: dict, objects: list):
        self.refs, self.index, self.rest, self.stash = {}, {}, {}, None
        if "git" not in snap:
            return
        with tempfile.TemporaryDirectory() as place, tarfile.open(fileobj=io.BytesIO(files.git("cat-file", "blob", snap["git"], work=None))) as tar:
            tar.extractall(place, filter="data")
            for path in ("objects/info", "refs"):
                Path(place, path).mkdir(parents=True, exist_ok=True)
            Path(place, "objects/info/alternates").write_text("".join(f"{path}\n" for path in objects))
            for line in git(place, "for-each-ref", "--format=%(refname) %(objectname) %(symref)").split("\n")[:-1]:
                name, id, points = line.split(" ", 2)
                if not points:
                    self.refs[name] = id
            head = git(place, "symbolic-ref", "-q", "HEAD", ok=(0, 1)).strip()
            self.refs["HEAD"] = head or git(place, "rev-parse", "HEAD").strip()
            for entry in git(place, "ls-files", "-s", "-z").split("\0")[:-1]:
                what, _, path = entry.partition("\t")
                self.index[path] = (*self.index.get(path, ()), what)
            for path in Path(place).rglob("*"):
                name = str(path.relative_to(place))
                if name == "logs/refs/stash":
                    self.stash = path.read_bytes()
                elif path.is_file() and name not in PASSING and not name.startswith(("refs/", "logs/", "reftable/", "objects/", "sharedindex.")):
                    self.rest[name] = path.read_bytes()


def git(own, *args, input=None, ok=(0,), objects=()) -> str:
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env.update(GIT_DIR=str(own), GIT_WORK_TREE=str(own), LC_ALL="C", GIT_ALTERNATE_OBJECT_DIRECTORIES=":".join(map(str, objects)))
    ran = subprocess.run(["git", "-c", "core.quotePath=false", "-c", "core.fsmonitor=false", "-c", f"core.hooksPath={os.devnull}", *args], cwd=own, env=env,
                         input=input and input.encode(errors="surrogateescape"), capture_output=True, pass_fds=HOLDS.get())
    if ran.returncode not in ok:
        raise LabError(f"git {args[0]} failed on {own}: {ran.stderr.decode(errors='replace').strip()[-1000:]}")
    return ran.stdout.decode(errors="surrogateescape")


def differ(a: dict, b: dict) -> set:
    return {key for key in a.keys() | b.keys() if a.get(key) != b.get(key)}


class Merge:
    """What it takes to bring the change from `old` to `new` into the directory of `files`, which is `now`.

    `within` is a pair of snapshots: only what differs between those two is looked at. `force` overwrites what
    has something else by now, `leave` leaves that as it is.
    """

    def __init__(self, files: Files, old: dict, new: dict, now: dict, within=None, force=False, leave=False, objects=()):
        self.files, self.new, self.clash = files, new, []
        self.trees = {}
        for part, name in (("tree", ""), ("tmp", "/tmp/")):
            root = files.work if part == "tree" else files.tmp
            want = files.diff(now[part], new[part])
            if not force:
                asked, since = files.diff(old[part], new[part]), files.diff(old[part], now[part])
                want = {path: what for path, what in want.items() if path in asked}
                if within:
                    mine = files.diff(within[0][part], within[1][part])
                    want = {path: what for path, what in want.items() if path in mine}
                if leave:
                    want = {path: what for path, what in want.items() if path not in since}
                self.clash += [name + path for path in want if path in since]
            lost = {*files.in_the_way(root, want), *(files.unsaved(part) & want.keys() if want else ())}
            self.clash += [f"{name}{path} (not in any snapshot, so it would be lost)" for path in sorted(lost)]
            self.trees[part] = (root, want)
        self.repo = files.repo()
        self.refs, self.index, self.rest = set(), set(), set()
        if len({state.get("git") for state in (old, new, now, *(within or ()))}) == 1 or not self.repo:
            return
        self.objects = [path for path in dict.fromkeys(map(str, (self.repo[1] / "objects", *objects))) if os.path.isdir(path)]
        read = {}
        for state in (old, new, now, *(within or (old, new))):
            if state.get("git") not in read:
                read[state.get("git")] = Git(files, state, self.objects)
        a, b, live, first, last = (read[state.get("git")] for state in (old, new, now, *(within or (old, new))))
        self.want, self.live = b, live
        for part in ("refs", "index", "rest"):
            then, goal, here = getattr(a, part), getattr(b, part), getattr(live, part)
            # Forced or not, a branch the fork had nothing to do with is left alone.
            want = differ(goal, here) & differ(then, goal) & differ(getattr(first, part), getattr(last, part))
            if leave:
                want -= differ(then, here)
            setattr(self, part, want)
            if not force:
                self.clash += [f"{key} (staged)" if part == "index" else key if part == "refs" else f".git/{key}" for key in want & differ(then, here)]
        tip = a.refs.get("HEAD")  # its branch is not moved while another is checked out, unless that is where all this was going
        if self.refs & {"HEAD", tip} and not force and "HEAD" not in self.clash and live.refs.get("HEAD") not in (tip, b.refs.get("HEAD")):
            if leave:
                self.refs -= {"HEAD", tip}
            else:
                self.clash.append("HEAD")
        if b.stash != live.stash and "refs/stash" in differ(a.refs, b.refs) and live.refs.get("refs/stash") == b.refs.get("refs/stash"):
            self.refs.add("refs/stash")  # its log was still to come when an apply was killed
        if (self.repo[0] / "index.lock").exists() and self.index:
            raise LabError(f"git is at work in {files.work} ({self.repo[0] / 'index.lock'} exists)")

    def changes(self) -> list:
        """(status, what) of everything it will write: files by their path, the rest in words."""
        files = self.trees["tree"][1]
        out = [(what[0], path) for path, what in files.items()]
        if self.trees["tmp"][1] and not out:
            out.append(("M", "files in the /tmp of the run it was forked from"))
        if not self.repo or not (self.refs or self.index or self.rest):
            return out
        short = lambda id: id[:7] if id and not id.startswith("refs/") else name_of(id)
        for name in sorted(self.refs):
            old, new = self.live.refs.get(name), self.want.refs.get(name)
            out.append(("M" if old and new else "A" if new else "D", f"{name_of(name)} ({' to '.join(short(id) for id in (old, new) if id)})"))
        staged = self.index - files.keys()
        if staged and not self.refs:  # moving a branch does it as well
            out.append(("M", f"what is staged of {', '.join(sorted(staged)[:3])}" + (f" and {len(staged) - 3} more" if len(staged) > 3 else "")))
        return out + [("M" if name in self.live.rest and name in self.want.rest else "A" if name in self.want.rest else "D", f".git/{name}") for name in sorted(self.rest)]

    def empty(self) -> bool:
        return not (any(want for _, want in self.trees.values()) or self.refs or self.index or self.rest)

    def private(self) -> dict:
        """The modes of the files it deletes that not everyone may read, which is more than a snapshot knows."""
        modes = {part: {path: mode_of(root / path) for path, what in want.items() if what[0] == "D"} for part, (root, want) in self.trees.items()}
        return {part: {path: mode for path, mode in found.items() if mode is not None and mode & 0o044 != 0o044} for part, found in modes.items()}

    def prepare(self, made: Path, mode):
        """Everything that needs room on the disk. It changes nothing anyone can see. `mode` gives that of a new file, from its part and path."""
        if self.refs or self.index:
            bring(made, self.repo[1] / "objects")
        for part, (root, want) in self.trees.items():
            self.files.stage(root, want, self.new[part], lambda path, part=part: mode(part, path))

    def write(self, why: str):
        for root, want in self.trees.values():
            self.files.adopt(root, want)
        if self.refs:
            self.write_refs(why)
        if self.index:
            lines, some = [], next(iter({**self.live.index, **self.want.index}.values()))[0]
            for path in sorted(self.index):
                lines.append(f"0 {'0' * len(some.split()[1])}\t{path}\0")
                lines += [f"{what}\t{path}\0" for what in self.want.index.get(path, ())]
            git(self.repo[0], "update-index", "-z", "--index-info", input="".join(lines), objects=self.objects)
        for name in sorted(self.rest):
            put(self.repo, name, self.want.rest.get(name))

    def write_refs(self, why: str):
        """Through git, so that each move is checked against what was read, and is in the reflog."""
        own, goal, here = self.repo[0], self.want.refs, self.live.refs
        moved, none = sorted(self.refs - {"HEAD"}), "0" * len(next((id for name, id in {**goal, **here}.items() if name != "HEAD"), ""))
        put_in = "".join(f"update {name} {goal[name]} {here.get(name, none)}\n" for name in moved if name in goal)
        if put_in:
            git(own, "update-ref", "-m", why, "--stdin", input=put_in, objects=self.objects)
        if "HEAD" in self.refs:
            if goal["HEAD"].startswith("refs/"):
                git(own, "symbolic-ref", "-m", why, "HEAD", goal["HEAD"])
            else:
                git(own, "update-ref", "--no-deref", "-m", why, "HEAD", goal["HEAD"], objects=self.objects)
        taken_out = "".join(f"delete {name} {here[name]}\n" for name in moved if name not in goal)
        if taken_out:
            git(own, "update-ref", "-m", why, "--stdin", input=taken_out, objects=self.objects)
        if "refs/stash" in self.refs and "refs/stash" in goal:  # the stashes below the first are only in its log
            put(self.repo, "logs/refs/stash", self.want.stash)


def name_of(ref: str) -> str:
    if ref == "refs/stash":
        return "the stash"
    for kind, word in (("refs/heads/", "branch"), ("refs/tags/", "tag")):
        if ref.startswith(kind):
            return f"{word} {ref.removeprefix(kind)}"
    return ref


def bring(made: Path, into: Path):
    """Copy the git objects a fork made. A pack's index goes last, since with it git takes the pack to be there."""
    for path in sorted(made.rglob("*"), key=lambda path: path.suffix == ".idx") if made.is_dir() else ():
        target = into / path.relative_to(made)
        if path.is_file() and path.parent.name != "info" and not target.exists():
            target.parent.mkdir(parents=True, exist_ok=True)
            temp = target.with_name(f"tmp_obj_{os.getpid()}_{target.name}")  # `git gc` clears these away, should we be killed
            try:
                shutil.copy2(path, temp)
                os.replace(temp, target)
            except OSError as error:
                temp.unlink(missing_ok=True)
                raise LabError(f"could not write to {into}: {error.strerror}") from None


def put(repo: tuple, name: str, content):
    root = repo[1] if name.startswith(SHARED) else repo[0]
    target = root / name
    if content is None:
        target.unlink(missing_ok=True)
        while target.parent != root and target.parent.is_dir() and not any(target.parent.iterdir()):
            target = target.parent  # git takes an empty rebase-merge/ for a rebase under way
            target.rmdir()
        return
    target.parent.mkdir(parents=True, exist_ok=True)
    temp = target.with_name(target.name + ".lab")
    temp.write_bytes(content)
    os.replace(temp, target)


@contextmanager
def held(files: Files):
    """One apply at a time for each directory."""
    try:
        fd = os.open(files.work, os.O_RDONLY)
    except OSError as error:
        raise LabError(f"{files.work}: {error.strerror}") from None
    try:
        with hold(fd):
            files.unstage()  # of one that was killed
            try:
                yield
            finally:
                files.unstage()
    finally:
        os.close(fd)


def parts(run: Run) -> tuple:
    if not run.head.get("parent"):
        raise LabError(f"{run.id} worked in {run.head['dir']} itself, so its changes are already there")
    if "final" not in run.head:
        raise LabError(f"{run.id} has not finished, so it has no result to apply")
    parent = Run(run.head["parent"])
    mine = Files(run).repo()
    made = mine[1] / "objects" if mine else run.path / "none"
    return parent, Files(parent), made, [made, *run.head.get("lent", {}).values()]


def stop_at(clash: list, what: str, way_out: str):
    if clash:
        shown = "".join(f"\n  {path}" for path in sorted(clash)[:10]) + (f"\n  and {len(clash) - 10} more" if len(clash) > 10 else "")
        raise LabError(f"{what}, so nothing was written:{shown}\n{way_out}")


def steady(run: Run, files: Files):
    """Another fork's apply that was cut short left this directory in between, and what is there now is nobody's work."""
    for other in runs():
        if other.id != run.id and (other.head.get("applied") or {}).get("under_way") and Run(other.head["parent"]).head["files"] == str(files.work):
            raise LabError(f"an apply of {other.id} to {files.work} was cut short: `lab apply {other.id}` finishes it, `lab apply {other.id} --undo` takes it back")


def apply(run: Run, force=False) -> list:
    """Bring a fork's changes in, unless something it changed was changed there too. Gives (status, what) of what was written.

    `force` makes the directory's files exactly the run's. Either way what was there is kept, and `undo` puts it back.

    A run that went on after it was applied is applied again on top, only what is new in it. `applied` then has the one before in `prior`.
    """
    place = parent, files, made, objects = parts(run)
    with held(files):
        steady(run, files)
        run.head.update(Run(run.id).head)  # another process may have applied it while this one waited
        if (run.head.get("applied") or {}).get("under_way"):  # cut short: what is there now is not what was there before
            take_back(run, *place, leave=force)
        final, prior = run.head["final"], run.head.get("applied")
        old = prior["final"] if prior and prior["final"] != final and not force else run.head["start"]
        now = files.save()
        merge = Merge(files, old, final, now, force=force, objects=objects)
        lost = [path for path in merge.clash if "not in any snapshot" in path]
        stop_at(lost, f"{files.work} has files in the way", "move them first")
        stop_at(merge.clash, f"{files.work} has changed since {run.id} was forked",
                f"`lab apply {run.id} --force` makes the files exactly {run.id}'s, and `--undo` can take that back")
        if not merge.empty():
            applied = {"before": now, "old": old, "final": final, "force": force, "prior": prior, "private": merge.private()}
            merge.prepare(made, lambda part, path: mode_of((Path(run.head["files"]) if part == "tree" else run.path / "tmp") / path))
            run.update(applied={**applied, "under_way": True})  # first: an apply cut short can be undone as well
            try:
                merge.write(f"lab apply {run.id}")
            except (LabError, OSError, KeyboardInterrupt) as error:
                files.unstage()
                take_back(run, *place)
                raise LabError(f"{str(error) or 'interrupted'}\n{files.work} is as it was before") from None
            grown(parent, files)
            run.update(applied=applied)
        return merge.changes()


def undo(run: Run) -> list:
    """Put back what `apply` changed, every time it was applied. Whatever else was done in the directory since stays."""
    place = parts(run)
    with held(place[1]):
        steady(run, place[1])
        run.head.update(Run(run.id).head)
        if not run.head.get("applied"):
            raise LabError(f"{run.id} is not applied")
        changes, last = {}, run.head["applied"]
        while applied := run.head["applied"]:
            try:
                changes.update({path: status for status, path in take_back(run, *place)})
            except LabError as error:
                if applied is not last:
                    raise LabError(f"the last `lab apply {run.id}` is taken back, the one before it is not: {error}") from None
                raise
            except KeyboardInterrupt:
                if run.head["applied"].get("under_way"):
                    raise LabError(f"interrupted halfway: `lab apply {run.id} --undo` goes on with it") from None
                raise
        return [(status, path) for path, status in changes.items()]


def take_back(run: Run, parent: Run, files: Files, made: Path, objects: list, leave=False) -> list:
    """Put back what the last apply changed."""
    applied = run.head["applied"]
    final, before = applied["final"], applied["before"]
    merge = Merge(files, final, before, files.save(), within=(before if applied["force"] else applied["old"], final), leave=leave, objects=objects)
    stop_at(merge.clash, f"{files.work} has changed since {run.id} was applied",
            f"put those back by hand (`lab show {run.id} --diff` has what {run.id} changed), or commit what you have and use git")
    modes = applied.get("private", {})
    merge.prepare(made, lambda part, path: modes.get(part, {}).get(path))
    run.update(applied={**applied, "under_way": True})
    merge.write(f"lab apply --undo {run.id}")
    files.unstage()
    grown(parent, files)
    run.update(applied=applied["prior"])
    return merge.changes()


def grown(parent: Run, files: Files):
    """The result of a finished fork is now what was just applied to it as well. One that is running saves it when it ends."""
    if "final" in parent.head and parent.head.get("parent") and not parent.running():
        Run(parent.id).update(final=files.save())


def left(run: Run) -> list:
    """What `apply` leaves where it is: changes in repositories inside the directory, each with a history of its own."""
    inner = Files(Run(run.head["parent"])).loose()[0]
    out = []
    for layer in run.head.get("layers", ()):
        upper = Path(layer["upper"])
        if layer["path"] in inner and any(".git" not in path.relative_to(upper).parts and not path.is_dir() for path in upper.rglob("*")):
            out.append(f"{layer['path']} is a repository of its own, so what {run.id} changed in it is still in {upper}")
    return out


def instead(run: Run) -> list:
    """Take back the other fork of the same run that is applied, then apply this one."""
    for other in reversed(runs()):
        if other.id != run.id and other.head.get("parent") == run.head.get("parent") and other.head.get("applied"):
            undo(other)
    return apply(run)
