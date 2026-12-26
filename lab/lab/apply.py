"""Bring what a fork did into the directory it was forked from, and take it back out.

Both are the same three-way merge, of files, branches and staged changes alike: what is `new` goes in where the directory still
has what is `old`, and if it has something else by now nothing is written at all.
"""
import filecmp
import hashlib
import os
import re
import shlex
import shutil
import signal
import stat
import subprocess
import tempfile
import threading
from contextlib import contextmanager
from pathlib import Path

from .files import CONFIGS, MAKING, TMP, Changed, Files, exchange, git, git_dirs, hold, mode_of, named, odd, regular, shared, sight, through, under
from .store import LabError, Run, runs

PASSING = ("HEAD", "ORIG_HEAD", "FETCH_HEAD", "COMMIT_EDITMSG", "index", "packed-refs", "gc.log", "gc.pid", "info/refs")  # handled below, or of no use to anyone else

KEPT = ("index", "objects", "refs", "logs", "reftable", *PASSING[1:])  # of a .git: what git says better itself, or keeps only for its own use

MEANT, EMPTY = "meant to be added", ("e69de29bb2d1d6434b8b29ae775ad8c2e48c5391", "473a0f4c3be8a93681a267e3b1e9a7dcda1185436fe141f7749120a303721813")  # see `meant`

SKIP, HELD = "skip-worktree", "assume-unchanged"  # what git was told of a file, in the words of `git update-index`. A sparse checkout is made of the first

FORMAT, VERSION = "extensions.refstorage", "core.repositoryformatversion"  # how a repository keeps its refs, which is no change to them

STASHES = ("log", "-g", "--format=%H %gs", "refs/stash", "--")  # the ones below the first are only in its log


@contextmanager
def unpacked(whose: str):
    """A place to unpack a snapshot of a .git in. What git finds wrong with it is said of the .git and not of that place."""
    with tempfile.TemporaryDirectory() as place:
        try:
            yield place
        except LabError as error:
            raise LabError(str(error).replace(place, whose)) from None


class Git:
    """A snapshot of a .git, read by git itself: branches and tags, HEAD, the staged state of every file, and its other files."""

    def __init__(self, files: Files, snap: dict, objects: list, whose="the .git in a snapshot"):
        self.refs, self.index, self.rest, self.stash, self.log, self.tables = {}, {}, {}, [], None, False
        if "git" not in snap:
            return
        with unpacked(whose) as place:
            files.unpack(snap, Path(place))
            for path in ("objects/info", "refs"):
                Path(place, path).mkdir(parents=True, exist_ok=True)
            Path(place, "objects/info/alternates").write_text("".join(f"{path}\n" for path in objects))
            for line in git(place, "for-each-ref", "--format=%(refname) %(objectname) %(symref)").split("\n")[:-1]:
                name, id, points = line.split(" ", 2)
                self.refs[name] = points or id
            head = git(place, "symbolic-ref", "-q", "HEAD", ok=(0, 1)).strip()
            self.refs["HEAD"] = head or git(place, "rev-parse", "HEAD").strip()
            told = {}
            for entry in git(place, "ls-files", "-v", "-s", "-z").split("\0")[:-1]:
                what, _, path = entry.partition("\t")
                tag, _, what = what.partition(" ")
                self.index[path] = (*self.index.get(path, ()), what)
                if tag in "Shs":
                    told[path] = (*((SKIP,) if tag in "Ss" else ()), *((HELD,) if tag in "hs" else ()))
            empty = any(what.split()[1].startswith(EMPTY) for all in self.index.values() for what in all)
            for path, flags in told.items():
                self.index[path] += flags
            for path in meant(place) if empty else ():
                self.index[path] = (MEANT,)
            if "refs/stash" in self.refs:
                self.stash = [tuple(line.split(" ", 1)) for line in git(place, *STASHES).split("\n")[:-1]]
            self.tables = Path(place, "reftable").is_dir()
            for path in Path(place).rglob("*"):
                name = str(path.relative_to(place))
                if name == "logs/refs/stash":
                    self.log = path.read_bytes()
                elif name.startswith("hooks/") and path.is_file():
                    self.rest[name] = (path.read_bytes(), os.access(path, os.X_OK))
                elif path.is_file() and name not in PASSING and not name.startswith(("refs/", "logs/", "reftable/", "objects/", "sharedindex.")):
                    self.rest[name] = path.read_bytes()


def meant(own) -> list:
    """The files that were only announced, with `git add -N`: to all but `--debug` they are empty ones that are staged."""
    out, path = [], ""
    for line in git(own, "ls-files", "--debug", "-z").replace("\0", "\0\n").split("\n"):  # a path that ends in NUL, and then lines about it
        if line.endswith("\0"):
            path = path + line[:-1]
            continue
        if found := re.fullmatch(r"  size: \d+\tflags: ([0-9a-f]+)", line):
            out += [path] if int(found[1], 16) & 1 << 29 else []
            path = ""
        elif not re.fullmatch(r"  (ctime|mtime|dev|uid): .*", line):
            path += line + "\n"  # of a name with a line break in it
    return out


def commits(git: Git) -> set:
    """The ids of everything a repository needs, but for what those lead to."""
    staged = (what.split()[1] for all in git.index.values() for what in all if what not in (MEANT, SKIP, HELD) and not what.startswith("160000"))
    stashed = (id for id, _ in git.stash)
    return {id for id in (*git.refs.values(), *staged, *stashed) if not id.startswith("refs/") and id.strip("0")}


def missing(files: Files, snap: dict, now: dict, objects) -> str:
    """Why git would not work in a copy of an earlier snapshot, "" if it would. A snapshot has the names of commits, and the project's git the commits."""
    dirs = files.repo()
    if "git" not in snap or snap["git"] == now.get("git"):
        return ""
    if not dirs:
        return f"{files.work} was a git repository then, and is none now"
    objects = [str(dirs[1] / "objects"), *objects]
    try:
        if has_all(dirs[0], *(Git(files, state, objects) for state in (snap, now)), objects):
            return ""
    except LabError:
        pass  # git can't so much as list what was there then
    return f"git in {files.work} has since deleted commits or files that were in it then, as `git gc` does with what nothing refers to any more"


def has_all(own: Path, want: Git, have: Git, objects=()) -> bool:
    """Whether a repository that has all of `have` has all that `want` leads to."""
    want, have = commits(want), commits(have)
    try:
        git(own, "rev-list", "--objects", "--quiet", "--stdin", input="".join([*(f"{id}\n" for id in want - have), *(f"^{id}\n" for id in have)]), objects=objects)
    except LabError:
        return False
    return True


def differ(a: dict, b: dict) -> set:
    return {key for key in a.keys() | b.keys() if a.get(key) != b.get(key)}


class Merge:
    """What it takes to bring the change from `old` to `new` into the directory of `files`, which is `now`.

    `within` is a pair of snapshots: only what differs between those two is looked at. `force` overwrites what
    has something else by now, `leave` leaves that as it is. `come` and `go` are whole folders, by path, that nobody else has: repositories,
    and what a fork made at a path in /tmp its task names. `come` are to be copied from the fork, `go` are to be deleted.

    `there` are the files it need not write, since they are there: git ignored them, so no snapshot of the directory had them. `theirs` is what that
    was for the apply that is taken back, which must not delete them.

    The files are in three parts: those of the directory, those of its run's own /tmp, and those the task names in the real /tmp, which only
    a run that is no fork works on.
    """

    def __init__(self, files: Files, old: dict, new: dict, now: dict, within=None, force=False, leave=False, objects=(), names=(), theirs=None):
        self.files, self.new, self.clash, self.elsewhere, self.come, self.go = files, new, [], [], {}, {}
        self.trees, self.there, self.seen, self.now = {}, {}, {}, now
        real = all("named" in state for state in (old, new, now))
        for part, name in (("tree", ""), ("tmp", "/tmp/"), *([("named", "/tmp/")] if real else [])):
            root = {"tree": files.work, "tmp": files.tmp, "named": TMP}[part]
            want = files.diff(now[part], new[part])
            if real and part == "tmp":
                want = {path: what for path, what in want.items() if not f"{path}/".startswith(tuple(f"{name}/" for name in names))}
            if not force:
                asked, since = files.diff(old[part], new[part]), files.diff(old[part], now[part])
                want = {path: what for path, what in want.items() if path in asked}
                if within:
                    mine = files.diff(within[0][part], within[1][part])
                    want = {path: what for path, what in want.items() if path in mine}
                if leave:
                    want = {path: what for path, what in want.items() if path not in since}
                if part != "tmp":  # in a /tmp nobody else sees, the last one to write is right
                    self.clash += [name + path for path in want if path in since]
            for path in (theirs or {}).get(part, ()):
                want.pop(path, None)
            self.seen[part] = {path: sight(there) if (there := under(root, path)) else None for path in want}  # and then that they are still as in `now`
            lost, self.there[part] = files.in_the_way(root, want)
            for path in self.there[part]:
                del want[path]
            lost = {*lost, *(files.unsaved(part) & want.keys() if want else ())}
            if part == "named" and want and files.pick(TMP, names) != now[part]:
                raise Changed(f"{TMP}/{min(want)}")
            self.clash += [f"{name}{path} (not in any snapshot, so it would be lost)" for path in sorted(lost)]
            self.trees[part] = (root, want)
        self.repo = files.repo()
        self.refs, self.index, self.rest = set(), set(), set()
        if len({state.get("git") for state in (old, new, now, *(within or ()))}) == 1 or not (old.get("git") and new.get("git")):
            return  # one that came to be or was deleted is not merged: see `made_in`
        if not self.repo:
            if old["git"] != new["git"] and not force and not leave:
                self.clash.append(".git (deleted since)")
            return
        self.objects = [path for path in dict.fromkeys(map(str, (self.repo[1] / "objects", *objects))) if os.path.isdir(path)]
        read = {}
        for state in (old, new, now, *(within or (old, new))):
            if state.get("git") not in read:
                read[state.get("git")] = Git(files, state, self.objects, f"{files.work}/.git" if state is now else "the fork's .git")
        a, b, live, first, last = (read[state.get("git")] for state in (old, new, now, *(within or (old, new))))
        for state in read.values():
            if state.tables != live.tables:
                state.rest["config"] = self.as_kept(state.rest.get("config", b""), live)
        self.want, self.live = b, live
        for part in ("refs", "index", "rest"):
            then, goal, here = getattr(a, part), getattr(b, part), getattr(live, part)
            # Forced or not, a branch the fork had nothing to do with is left alone.
            want = differ(goal, here)
            if not (force and part == "index" and self.refs & {"HEAD", live.refs.get("HEAD")}):  # or what the commit before had would be staged on the new one
                want &= differ(then, goal) & differ(getattr(first, part), getattr(last, part))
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
        if "refs/stash" in self.refs or b.stash not in (a.stash, live.stash) and first.stash != last.stash:  # the ones below the first are not in its ref
            killed = any(words.startswith("lab apply ") for _, words in live.stash)  # an apply was, before it wrote the log: those are the words of `write_refs`
            if a.stash == live.stash or killed or force:
                self.refs.add("refs/stash")
            elif leave:
                self.refs.discard("refs/stash")
            elif "refs/stash" not in self.clash:
                self.clash.append("refs/stash")
        for name in sorted(self.rest):
            if name.startswith("hooks/") and (self.repo[1] / name).is_symlink():
                if leave:
                    self.rest.discard(name)
                else:
                    self.clash.append(f".git/{name} (a link, not in any snapshot, so it would be lost)")
        there = checked_out(self.repo) if self.refs else {}
        for name in sorted(there.keys() & {*self.refs, "HEAD" in self.refs and b.refs.get("HEAD")}):  # it would be moved under the files there
            if leave:
                self.refs -= {"HEAD", name}
            else:
                self.elsewhere.append(f"{name_of(name)} (in {there[name]})")
        if (self.repo[0] / "index.lock").exists() and self.index:
            raise LabError(f"git is at work in {files.work} ({self.repo[0] / 'index.lock'} exists)")

    def as_kept(self, config: bytes, live: Git) -> bytes:
        """The settings of a repository that `git refs migrate` was run on, as if it still kept its refs the way that of the directory does."""
        with self.files.config(config) as copy, self.files.config(live.rest.get("config", b""), "live") as here:
            change = lambda *args: self.files.git("config", "--file", str(copy), *args, work=None, ok=(0, 5))
            listed = lambda file: self.files.git("config", "--file", str(file), "--list", "-z", work=None)
            for key in (VERSION, FORMAT):
                change(key, was) if (was := self.files.setting(here, key)) else change("--unset", key)
            return here.read_bytes() if listed(copy) == listed(here) else copy.read_bytes()

    def changes(self) -> list:
        """(status, what) of everything it will write: files by their path, the rest in words."""
        files = self.trees["tree"][1]
        out = [(what[0], path) for path, what in files.items()] + [(what[0], f"/tmp/{path}") for path, what in self.trees.get("named", (0, {}))[1].items()]
        out += [(status, f"{path}/" if os.path.isabs(path) else f"{path} (a repository)") for status, all in (("A", self.come), ("D", self.go)) for path in all]
        if self.trees["tmp"][1] and not out:
            out.append(("M", "files in the /tmp of the run it was forked from"))
        if not self.repo or not (self.refs or self.index or self.rest):
            return out
        short = lambda id: id[:7] if id and not id.startswith("refs/") else name_of(id)
        for name in sorted(self.refs):
            old, new = self.live.refs.get(name), self.want.refs.get(name)
            if old == new:  # the first of the stashes stays, and others don't
                out.append(("M", name_of(name)))
                continue
            out.append(("M" if old and new else "A" if new else "D", f"{name_of(name)} ({' to '.join(short(id) for id in (old, new) if id)})"))
        staged = self.index - files.keys()
        if staged and not self.refs:  # moving a branch does it as well
            out.append(("M", f"what is staged of {', '.join(sorted(staged)[:3])}" + (f" and {len(staged) - 3} more" if len(staged) > 3 else "")))
        return out + [("M" if name in self.live.rest and name in self.want.rest else "A" if name in self.want.rest else "D", f".git/{name}") for name in sorted(self.rest)]

    def empty(self) -> bool:
        return not (any(want for _, want in self.trees.values()) or self.refs or self.index or self.rest or self.come or self.go)

    def private(self) -> dict:
        """The modes of the files it deletes that not everyone may read, which is more than a snapshot knows."""
        modes = {part: {path: mode_of(root / path) for path, what in want.items() if what[0] == "D"} for part, (root, want) in self.trees.items()}
        return {part: {path: mode for path, mode in found.items() if mode is not None and mode & 0o044 != 0o044} for part, found in modes.items()}

    def aside(self, path: str) -> Path:
        """Where to prepare a folder, or put one out of sight, so that moving it is one step."""
        return self.files.staging(TMP if os.path.isabs(path) else self.files.work)

    def keep(self, into: Path):
        """Store the git objects that only what is about to be replaced leads to: the next `git gc` deletes those, and `undo` needs them."""
        if not (self.refs or self.index):
            return
        stay = {id for refs in (self.want.refs, {name: id for name, id in self.live.refs.items() if name not in self.refs}) for id in refs.values()}
        stay = {id for id in stay if not id.startswith("refs/")}
        (into / "pack").mkdir(parents=True, exist_ok=True)
        # 128 is a repository that has lost some already
        git(self.repo[0], "pack-objects", "-q", "--revs", "--non-empty", "--exclude-promisor-objects", str(into / "pack/pack"), ok=(0, 128), objects=self.objects,
            input="".join([*(f"{id}\n" for id in commits(self.live) - stay), *(f"^{id}\n" for id in stay)]))

    def prepare(self, made: Path, mode, whose: str, run: Run = None):
        """Everything that needs room on the disk. It changes nothing anyone can see. `mode` gives that of a new file, from its part and path."""
        for n, path in enumerate(self.come):
            shutil.copytree(in_fork(run, path), self.aside(path) / f".come{n}", symlinks=True, ignore=odd)
        if self.refs or self.index:
            bring(made, self.repo[1] / "objects")
            if not has_all(self.repo[0], self.want, self.live):
                raise LabError(f"git in {self.files.work} has deleted commits or files {whose}, so nothing was written")
        for part, (root, want) in self.trees.items():
            self.files.stage(root, want, self.new[part], lambda path, part=part: mode(part, path))
            self.files.follow(part, want)

    def write(self, why: str):
        work = self.files.work
        for n, path in enumerate(self.go):  # first out of sight in one step, and `unstage` deletes them
            os.rename(work / path, gone := self.aside(path) / f".gone{n}")
            if content(gone, gone if Path(path).name == ".git" else None) != self.go[path]:
                exchange(gone, work / path, False)
                raise Changed(str(work / path))
        for part, (root, want) in self.trees.items():
            self.files.adopt(root, want, self.seen[part])
        for n, path in enumerate(self.come):
            (work / path).parent.mkdir(parents=True, exist_ok=True)
            os.rename(self.aside(path) / f".come{n}", work / path)
        if self.refs or self.index or self.rest:
            self.unmoved()
        if self.refs:
            self.write_refs(why)
        if self.index:
            lines, none = [], "0" * len(git(self.repo[0], "hash-object", "--stdin", input="").strip())
            for path in sorted(self.index):
                lines.append(f"0 {none}\t{path}\0")
                lines += [f"{what}\t{path}\0" for what in self.want.index.get(path, ()) if what not in (MEANT, SKIP, HELD)]
            git(self.repo[0], "update-index", "-z", "--index-info", input="".join(lines), objects=self.objects)
            for flag in (SKIP, HELD):
                if told := [f"{path}\0" for path in sorted(self.index) if flag in self.want.index.get(path, ())]:
                    git(self.repo[0], "update-index", "-z", f"--{flag}", "--stdin", input="".join(told), work=work)
            again = [path for path in sorted(self.index) if MEANT in self.want.index.get(path, ()) and os.path.lexists(work / path)]
            if again:
                git(self.repo[0], "-c", "core.sparseCheckout=false", "--literal-pathspecs", "add", "-N", "-f", "--pathspec-from-file=-", "--pathspec-file-nul", input="".join(f"{path}\0" for path in again), work=work)
        for name in sorted(self.rest):
            what = self.want.rest.get(name)
            put(self.repo, name, self.files.settle(name, what) if what and name in CONFIGS and self.files.head.get("parent") else what)

    def unmoved(self):
        """See that nobody has committed, staged or set anything since that this would write over."""
        since = self.files.stored()
        if since == self.now.get("git"):
            return
        since = Git(self.files, {"git": since} if since else {}, self.objects)
        for part in ("refs", "index", "rest"):
            for name in sorted(getattr(self, part)):
                if getattr(since, part).get(name) != getattr(self.live, part).get(name):
                    raise Changed({"refs": name_of(name), "index": f"what is staged of {name}", "rest": f".git/{name}"}[part])

    def write_refs(self, why: str):
        """Through git, so that each move is checked against what was read, and is in the reflog.

        What is new comes before what goes, but for a branch in the way of a new one: there is no `a` beside `a/b`.
        """
        own, goal, here = self.repo[0], self.want.refs, self.live.refs
        moved, none = self.refs - {"HEAD"}, "0" * len(git(own, "hash-object", "--stdin", input="").strip())
        link = lambda refs, name: refs.get(name, "").startswith("refs/")  # as origin/HEAD is one
        for name in sorted(name for name in moved if link(here, name)):
            git(own, "symbolic-ref", "-d", name)
        gone = {name for name in moved if name in here and not link(here, name) and (name not in goal or link(goal, name))}
        new = {name for name in moved if name in goal and name not in here}
        above = lambda name: {name[:at] for at, c in enumerate(name) if c == "/"}
        over = set().union(*map(above, new))
        first = {name for name in gone if name in over or above(name) & new or link(goal, name)}

        def send(lines: list):
            if lines:
                git(own, "update-ref", "-m", why, "--stdin", input="".join(lines), objects=self.objects)
        send([f"delete {name} {here[name]}\n" for name in sorted(first)])
        send([f"update {name} {goal[name]} {none if link(here, name) else here.get(name, none)}\n" for name in sorted(moved) if name in goal and not link(goal, name)])
        for name in sorted(name for name in moved if link(goal, name)):
            git(own, "symbolic-ref", name, goal[name])
        if "HEAD" in self.refs:
            if link(goal, "HEAD"):
                git(own, "symbolic-ref", "-m", why, "HEAD", goal["HEAD"])
            else:
                git(own, "update-ref", "--no-deref", "-m", why, "HEAD", goal["HEAD"], objects=self.objects)
        send([f"delete {name} {here[name]}\n" for name in sorted(gone - first)])
        if "refs/stash" in self.refs and "refs/stash" in goal:  # the stashes below the first are only in its log
            if self.want.log and not self.live.tables:
                put(self.repo, "logs/refs/stash", self.want.log)
                return
            git(own, "update-ref", "-d", "refs/stash")
            for id, words in reversed(self.want.stash):
                git(own, "stash", "store", "-m", words, id, objects=self.objects)


def checked_out(repo: tuple) -> dict:
    """The branches that other worktrees of this repository are on, and where."""
    out = {}
    for n, entry in enumerate(git(repo[0], "worktree", "list", "--porcelain").split("\n\n")):
        lines = dict(line.partition(" ")[::2] for line in entry.splitlines())
        # The first one is the main one, which git takes to be beside the .git, and a submodule's is not.
        mine = repo[0] == repo[1] if n == 0 else (git_dirs(Path(lines.get("worktree", "/"))) or (repo[0],))[0] == repo[0]
        if "branch" in lines and "prunable" not in lines and not mine:
            out[lines["branch"]] = lines["worktree"]
    return out


def name_of(ref: str) -> str:
    if ref == "refs/stash":
        return "the stash"
    for kind, word in (("refs/heads/", "branch"), ("refs/tags/", "tag")):
        if ref.startswith(kind):
            return f"{word} {ref.removeprefix(kind)}"
    return ref


def same(a: Path, b: Path) -> bool:
    if a.is_symlink() or b.is_symlink():
        return a.is_symlink() and b.is_symlink() and os.readlink(a) == os.readlink(b)
    return regular(a) and regular(b) and filecmp.cmp(a, b, shallow=False)


def made_in(run: Run) -> list:
    """The repositories a fork did not have when it started. No snapshot has them, and what else is in the fork's directory comes without them."""
    there = {layer["path"] for layer in run.head.get("layers", ())}
    own = os.path.lexists(Path(run.head["files"], ".git")) and "git" not in run.head["start"]
    inner, _, became = Files(run).loose()
    return [path for path in (*inner, *became) if path not in there] + ([".git"] if own else [])


def vacant(path: Path) -> bool:
    """Whether a folder can be put there: nothing is, or an empty one."""
    return not os.path.lexists(path) or path.is_dir() and not path.is_symlink() and not any(path.iterdir())


def in_fork(run: Run, path: str) -> Path:
    """Where a fork has a folder that `Merge` names: by its path in the project, or in /tmp."""
    return run.path / "tmp" / os.path.relpath(path, TMP) if os.path.isabs(path) else Path(run.head["files"], path)


def new_folders(run: Run) -> tuple:
    """The folders a fork has at paths in /tmp its task names, and those of them that `apply` can't bring along whole, since they were in part its parent's."""
    if "named" not in run.head["start"]:
        return [], []
    mine = run.path / "tmp"
    found = [path for path in sorted(run.head["named"]) if (folder := in_fork(run, path)).is_dir() and not folder.is_symlink()]
    found = [path for path in found if not any(Path(path).is_relative_to(other) for other in found if other != path)]
    laid = [Path(layer["path"]) for layer in run.head.get("layers", ()) if Path(layer["path"]).is_relative_to(mine)]
    torn = [path for path in found if any(place.is_relative_to(in_fork(run, path)) for place in laid)]
    return [path for path in found if path not in torn], torn


def dot_of(path: Path) -> Path:
    return path if path.name == ".git" else path / ".git"


def content(path: Path, dot: Path = None) -> str:
    """A hash of what a repository holds: files, branches, what is staged, settings. Not of how git keeps it, which changes
    when it only looks or tidies up."""
    dot, seen = dot or dot_of(path), hashlib.sha256()
    for folder, names, files in os.walk(path):
        names[:] = sorted(name for name in names if folder != str(dot) or name not in KEPT)
        for name in sorted([*files, *(name for name in names if os.path.islink(os.path.join(folder, name)))]):
            full = os.path.join(folder, name)
            if folder == str(dot) and name in KEPT:
                continue
            seen.update(os.fsencode(os.path.relpath(full, path)) + b"\0")
            if os.path.islink(full):
                seen.update(b"-> " + os.fsencode(os.readlink(full)))
            elif regular(full):
                seen.update(b"x" if os.access(full, os.X_OK) else b"-")
                with open(full, "rb") as file:
                    while part := file.read(1 << 20):
                        seen.update(part)
            seen.update(b"\0")
    for asked in () if not dot.exists() else (("ls-files", "-s", "-z"), ("for-each-ref", "--format=%(refname) %(objectname) %(symref)"), STASHES):
        seen.update(git(dot, *asked, ok=(0, 128)).encode(errors="surrogateescape") + b"\0")
    return seen.hexdigest()


def some(names: list, most=5) -> str:
    return ", ".join(names[:most]) + (f" and {len(names) - most} more" if len(names) > most else "")


def inner_commits(run: Run, files: Files) -> list:
    """The repositories inside that were there before, and at a commit a fork made and they don't have: (path, their .git as the fork has changed it, the original's
    as `git_dirs` gives it, the commit). A submodule has its .git in that of the project, or of the worktree."""
    out, over = [], {layer["path"]: layer for layer in run.head.get("layers", ())}
    ours, theirs = files.repo(), Files(run).repo()
    for path in files.loose()[0]:
        dirs = git_dirs(files.work / path)
        if not dirs or path not in over:
            continue
        for top, layer in ((files.work / path, over[path]), *([(ours[1] / "modules", over.get(str(theirs[1] / "modules"))), (ours[0] / "modules", over.get(str(ours[0] / "modules")))] if ours and theirs else [])):
            if layer and dirs[1].is_relative_to(top):
                rel = dirs[1].relative_to(top)
                read = lambda name: found.read_text().strip() if (found := through(layer, str(rel / name))) and found.is_file() else ""
                id = read("HEAD")
                if tables := read("reftable/tables.list").split():  # its HEAD is only there to look like one
                    id = tip_of(layer, rel, tables)
                elif id.startswith("ref: "):
                    name = id.removeprefix("ref: ")
                    id = read(name) or next((line.split(" ")[0] for line in read("packed-refs").splitlines() if line.endswith(f" {name}")), "")
                made = Path(layer["upper"], rel)
                if id and through({"upper": str(made), "lower": []}, "objects") and not git(dirs[0], "cat-file", "-t", id, ok=(0, 128)):
                    out.append((path, made, dirs, id))
                break
    return out


def tip_of(layer: dict, rel: Path, tables: list) -> str:
    """The commit a repository in an overlay is at, if it keeps its refs in tables, which only git reads."""
    with tempfile.TemporaryDirectory() as place:
        for folder in ("objects", "refs", "reftable"):
            Path(place, folder).mkdir()
        for name in ("HEAD", "config", "reftable/tables.list", *(f"reftable/{table}" for table in tables)):
            if found := through(layer, str(rel / name)):
                shutil.copy(found, Path(place, name))
        return git(place, "rev-parse", "-q", "--verify", "HEAD", ok=(0, 1)).strip()


def held_for(run: Run, files: Files) -> dict:
    """The ones that have a commit from that fork by now, and their .git."""
    inside = {path: git_dirs(files.work / path) for path in files.loose()[0]}
    return {path: dirs for path, dirs in inside.items() if dirs and git(dirs[0], "for-each-ref", f"refs/lab/{run.id}")}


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
    root = repo[1] if shared(name) else repo[0]
    target = root / name
    if content is None:
        target.unlink(missing_ok=True)
        while target.parent not in (root, root / "hooks") and target.parent.is_dir() and not any(target.parent.iterdir()):
            target = target.parent  # git takes an empty rebase-merge/ for a rebase under way
            target.rmdir()
        return
    target.parent.mkdir(parents=True, exist_ok=True)
    temp = root / MAKING / target.name  # `unstage` clears it away, should we be killed
    temp.parent.mkdir(exist_ok=True)
    data, runs = content if isinstance(content, tuple) else (content, False)  # a hook, which may be one that is switched off
    temp.write_bytes(data)
    if runs:
        temp.chmod(temp.stat().st_mode | 0o111)
    os.replace(temp, target)


@contextmanager
def deaf():
    """No Ctrl-C in here: it is short, and half of it is worse than a second's wait."""
    if threading.current_thread() is not threading.main_thread():  # which never gets one
        yield
        return
    was = {what: signal.signal(what, signal.SIG_IGN) for what in (signal.SIGINT, signal.SIGTERM)}
    try:
        yield
    finally:
        for what, handler in was.items():
            signal.signal(what, handler)


@contextmanager
def held(files: Files):
    """One apply at a time for each directory."""
    try:
        fd = os.open(files.work, os.O_RDONLY)
    except OSError as error:
        raise LabError(f"{files.work}: {error.strerror}") from None
    if not os.access(files.work, os.W_OK):
        os.close(fd)
        raise LabError(f"{files.work} can't be written to")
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
    end = next((e for e in reversed(run.log()) if e["kind"] == "end"), {})
    if end.get("copies") and not end.get("kept"):
        raise LabError(f"{run.id}'s work is in its copies, and none was kept: `lab ls` has them, and `lab apply` brings in the one you name")
    if not run.head.get("parent"):
        raise LabError(f"{run.id} worked in {run.head['dir']} itself, so its changes are already there")
    parent = Run(run.head["parent"])
    mine = Files(run).repo()
    made = mine[1] / "objects" if mine else run.path / "none"
    return parent, Files(parent), made, [made, run.path / "kept", *run.head.get("lent", {}).values()]


def stop_at(clash: list, what: str, way_out: str):
    if clash:
        shown = "".join(f"\n  {path}" for path in sorted(clash)[:10]) + (f"\n  and {len(clash) - 10} more" if len(clash) > 10 else "")
        raise LabError(f"{what}, so nothing was written:{shown}\n{way_out}")


def look(run: Run, files: Files) -> dict:
    """A snapshot of the directory as it is, with the files in the real /tmp that the task names."""
    now = files.save()
    return {**now, "named": files.pick(TMP, named(run.head))} if "named" in run.head["start"] else now


def steady(run: Run, files: Files):
    """Another fork's apply that was cut short left this directory in between, and what is there now is nobody's work."""
    for other in runs():
        if other.id != run.id and (other.head.get("applied") or {}).get("under_way") and Run(other.head["parent"]).head["files"] == str(files.work):
            raise LabError(f"an apply of {other.id} to {files.work} was cut short: `lab apply {other.id}` finishes it, `lab apply {other.id} --undo` takes it back")


def apply(run: Run, force=False, final: dict = None) -> list:
    """Bring a fork's changes in, unless something it changed was changed there too. Gives (status, what) of what was written.

    `force` makes the directory's files exactly the run's. Either way what was there is kept, and `undo` puts it back.

    `final` is the result to apply, if not the latest.

    A run that went on after it was applied is applied again on top, only what is new in it. `applied` then has the one before in `prior`.
    """
    place = parent, files, made, objects = parts(run)
    with held(files):
        steady(run, files)
        run.head = Run(run.id).head  # another process may have applied it while this one waited, or gone on with it
        if not final and "final" not in run.head:
            raise LabError(f"{run.id} is running; `lab wait {run.id}` first" if run.running() else
                           f"{run.id} died before it was done, so it has no result to apply: `lab say {run.id} 'go on'` first")
        if (run.head.get("applied") or {}).get("under_way"):  # cut short: what is there now is not what was there before
            take_back(run, *place, leave=force)
        final, prior = final or run.head["final"], run.head.get("applied")
        old = prior["final"] if prior and prior["final"] != final and not force else run.head["start"]
        if "named" in run.head["start"]:  # it may have come to name some since
            old, final = ({"named": run.head["start"]["named"], **state} for state in (old, final))
        now = look(run, files)
        merge = Merge(files, old, final, now, force=force, objects=objects, names=named(run.head))
        mine = Path(run.head["files"])
        merge.come = {path: content(mine / path) for path in made_in(run) if vacant(files.work / path) and dot_of(mine / path).is_dir()}
        merge.come.update({path: content(in_fork(run, path)) for path in new_folders(run)[0] if not os.path.lexists(path)})
        for path in [path for path in merge.trees.get("named", (0, {}))[1] if any((TMP / path).is_relative_to(folder) for folder in merge.come)]:
            del merge.trees["named"][1][path]  # it comes with the folder
        lost = [path for path in merge.clash if "not in any snapshot" in path]
        stop_at(lost, f"{files.work} has files in the way", "move them first")
        stop_at(merge.elsewhere, "another worktree is on a branch this would move", f"check out something else there, then `lab apply {run.id}`")
        if merge.clash:
            other = [f"{status} {path}" for status, path in Merge(files, old, final, now, force=True, objects=objects, names=named(run.head)).changes() if (status, path) not in merge.changes()]
            stop_at(merge.clash, f"{files.work} has changed since {run.id} was forked",
                    f"`lab apply {run.id} --force` makes the files exactly {run.id}'s, and `--undo` can take that back" +
                    (f". It also undoes what else was done here: {some(other)}" if other else ""))
        for _, theirs, dirs, id in inner_commits(run, files):  # before the commit that names them
            bring(theirs / "objects", dirs[1] / "objects")
            git(dirs[0], "update-ref", f"refs/lab/{run.id}", id)
        if not merge.empty():
            applied = {"before": now, "old": old, "final": final, "force": force, "prior": prior, "private": merge.private(), "repos": merge.come, "there": merge.there}
            merge.prepare(made, lambda part, path: mode_of((mine if part == "tree" else run.path / "tmp") / path), f"that those of {run.id} are built on", run)
            merge.keep(run.path / "kept")
            run.update(applied={**applied, "under_way": True})  # first: an apply cut short can be undone as well
            try:
                merge.write(f"lab apply {run.id}")
                with deaf():
                    grown(parent, files)
                    run.update(applied=applied)
            except (Exception, KeyboardInterrupt) as error:  # whatever it is, a directory left in between would be worse
                with deaf():  # to a second Ctrl-C
                    files.unstage()
                    take_back(run, *place, leave=isinstance(error, Changed))
                if isinstance(error, Changed):
                    raise LabError(f"{error} was changed while this was being applied, so that was taken back; `lab apply {run.id}` looks again") from None
                why = "interrupted" if isinstance(error, KeyboardInterrupt) else str(error) if isinstance(error, (LabError, OSError)) else repr(error)
                raise LabError(f"{why}\n{files.work} is as it was before") from None
        return merge.changes()


def undo(run: Run) -> list:
    """Put back what `apply` changed, every time it was applied. Whatever else was done in the directory since stays."""
    place = parts(run)
    with held(place[1]):
        steady(run, place[1])
        run.head = Run(run.id).head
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
        for dirs in held_for(run, place[1]).values():
            git(dirs[0], "update-ref", "-d", f"refs/lab/{run.id}")
        shutil.rmtree(run.path / "kept", ignore_errors=True)
        return [(status, path) for path, status in changes.items()]


def take_back(run: Run, parent: Run, files: Files, made: Path, objects: list, leave=False) -> list:
    """Put back what the last apply changed."""
    applied = run.head["applied"]
    final, before = applied["final"], applied["before"]
    merge = Merge(files, final, before, look(run, files), within=(before if applied["force"] else applied["old"], final), leave=leave, objects=objects, names=named(run.head),
                  theirs=applied.get("there"))
    for path, was in applied.get("repos", {}).items():
        if os.path.lexists(files.work / path):
            if content(files.work / path) == was:
                merge.go[path] = was
            elif not leave:
                merge.clash.append(f"{path} (a {'folder' if os.path.isabs(path) else 'repository'}, so delete it yourself if nothing in it is worth keeping)")
    stop_at(merge.elsewhere, "another worktree is on a branch this would move", f"check out something else there, then `lab apply {run.id} --undo`")
    stop_at(merge.clash, f"{files.work} has changed since {run.id} was applied",
            f"put those back by hand (`lab show {run.id} --diff` has what {run.id} changed), or commit what you have and use git")
    modes = applied.get("private", {})
    if (merge.refs or merge.index) and (run.path / "kept").is_dir():
        bring(run.path / "kept", merge.repo[1] / "objects")
    merge.prepare(made, lambda part, path: modes.get(part, {}).get(path), f"that were there before {run.id} was applied")
    run.update(applied={**applied, "under_way": True})
    try:
        merge.write(f"lab apply --undo {run.id}")
    except Changed as error:
        raise LabError(f"{error} was changed while this was being taken back. {files.work} is only partly put back: `lab apply {run.id} --undo` goes on with it") from None
    except (LabError, OSError) as error:
        raise LabError(f"{error}\n{files.work} is only partly put back: see to that, and `lab apply {run.id} --undo` goes on with it") from None
    files.unstage()
    grown(parent, files)
    run.update(applied=applied["prior"])
    return merge.changes()


def grown(parent: Run, files: Files):
    """The result of a finished fork is now what was just applied to it as well. One that is running saves it when it ends."""
    if "final" in parent.head and parent.head.get("parent") and not parent.running():
        Run(parent.id).update(final=files.save())


def halfway(run: Run):
    """The directory an apply of this run left in between, if one did and it still exists."""
    if (run.head.get("applied") or {}).get("under_way"):
        place = Path(Run(run.head["parent"]).head["files"])
        return place if place.is_dir() else None
    return None


def left(run: Run) -> list:
    """What `apply` leaves where it is: work in repositories that were there before, each with a history of its own, and what it can't read."""
    files = Files(Run(run.head["parent"]))
    inner, _, became = files.loose()
    out, commits, unseen = [], held_for(run, files), []
    for layer in run.head.get("layers", ()):
        upper = Path(layer["upper"])
        if layer["path"] in commits:
            out.append(f"{layer['path']} is a repository of its own, so it was left as it is. What {run.id} committed in it is there as refs/lab/{run.id} "
                       f"(`git -C {shlex.quote(str(files.work / layer['path']))} checkout refs/lab/{run.id}`), and what it didn't commit is in {upper}")
        elif layer["path"] in inner and any(".git" not in path.relative_to(upper).parts and not path.is_dir() for path in upper.rglob("*")) \
                or layer["path"] in became and (upper / "objects").is_dir():
            out.append(f"{layer['path']} is a repository of its own, so what {run.id} changed in it is still in {upper}")
        elif layer["path"] not in (*inner, *became) and not os.path.isabs(layer["path"]) and any(upper.iterdir() if upper.is_dir() else ()):
            unseen.append(layer["path"] + "/")
    mine, brought, applied = Path(run.head["files"]), {}, run.head.get("applied")
    while applied:
        brought = {**applied.get("repos", {}), **brought}
        applied = applied["prior"]
    for path in made_in(run):
        if path not in brought or path != ".git" and content(mine / path) != brought[path]:  # the rest of a .git is merged once it is there
            out.append(f"there was a {path} already, so the repository {run.id} made is still in {mine / path}" if path.endswith(".git") else
                       f"{path} is a repository of its own, so what {run.id} changed in it is still in {mine / path}")
    folders, torn = new_folders(run)
    for path in folders + torn:
        folder = in_fork(run, path)
        if path in torn or any(not inside.is_dir() for inside in folder.rglob('*')) and (not os.path.lexists(path) or content(folder) != content(Path(path))):
            out.append(f"{path} was there already, so what {run.id} made there is still in {folder}" if path not in torn else
                       f"{path} was not brought along: a part of it is in {run.path / 'over'}, on top of what {run.head['parent']} had, and the rest in {folder}")
    there = {layer["path"] for layer in run.head.get("layers", ())}
    unseen += [path for path in Files(run).ignored() if path.rstrip("/") not in there and not same(mine / path, files.work / path)]
    if unseen:
        out.append(f"git ignores these, or did when {run.id} was forked, so they were left in {run.path}: {some(sorted(unseen, key=lambda path: (path.endswith('/'), path)))}")
    if gone := [path for path in run.head.get("ignored", ()) if not os.path.lexists(mine / path) and os.path.lexists(files.work / path)]:
        out.append(f"{run.id} deleted {some(gone)}, which git ignores, so here {'it stays' if len(gone) == 1 else 'they stay'}")
    if "git" in run.head["start"] and "git" not in run.head["final"]:
        out.append(f"{run.id} deleted .git, and here it stays")
    return out + [f"{path} could not be read, or was written to after {run.id} ended, so it is still in {mine / path}" for path in Files(run).unread()]


def instead(run: Run) -> list:
    """Take back the other fork of the same run that is applied, then apply this one. If that can't be done, the other one is applied again."""
    out = []
    try:
        for other in reversed(runs()):
            if other.id != run.id and other.head.get("parent") == run.head.get("parent") and (was := other.head.get("applied")):
                undo(other)
                out.append((other, was))
        return apply(run)
    except (Exception, KeyboardInterrupt) as error:
        for other, was in reversed(out):
            try:
                apply(other, was["force"], was["final"])
            except LabError as worse:
                raise LabError(f"{error or 'interrupted'}\n{other.id} was taken back for it, and could not be applied again: {worse}") from None
        raise
