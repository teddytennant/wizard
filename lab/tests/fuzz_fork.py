"""A fork that is applied must leave what the same commands leave when they are run in place, and `--undo` what was there before.

    python3 lab/tests/fuzz_fork.py 0 200

makes up commands from each of these seeds: files, .gitignore, branches, commits, stashes, repositories inside, and the paths in /tmp the task names.
"""
import os
import random
import shutil
import subprocess
import sys
import tempfile
from collections import Counter
from pathlib import Path

HERE = Path(__file__).parent
PATHS = ["a", "b", "d/c", "d/e/f", "v/x", "v/y", "g.log", "k/h.log", ".env"]
INNER = ["n", "k", "d/m"]
WHEN = "1700000000 +0000"  # so that the same commit has the same id


def rarer(rng: random.Random) -> str:
    """What git keeps besides files, branches and what is staged."""
    path, n, x, y = rng.choice(PATHS), rng.randrange(999), *rng.sample(["br0", "br1", "br2", "br1/x", "br2/x/y", "br0/z"], 2)
    return rng.choice([
        f"git branch -m {x} {y}", f"git branch -M {y}", f"git branch -D {x}", f"git branch -f {x}", f"git tag -d t{n % 3}; git tag t{n % 3}/v", f"git tag -d t{n % 3}/v; git tag t{n % 3}",
        "git checkout -q --detach", "git checkout -q main", "git commit -q --amend -m again", "git reset -q --soft HEAD~", f"git cherry-pick {x}", "git revert --no-edit HEAD", "git merge --abort",
        "git stash drop -q stash@{1}", "git stash clear", "git stash -q --include-untracked", f"git stash push -q -m w{n}", "git stash pop -q stash@{1}",
        f"git update-index --skip-worktree {path}", f"git update-index --no-skip-worktree {path}", f"git update-index --assume-unchanged {path}", f"git update-index --chmod=+x {path}",
        "git sparse-checkout set d", "git sparse-checkout set v", "git sparse-checkout set --no-cone '/*' '!/b'", "git sparse-checkout disable",
        "git refs migrate --ref-format=reftable", "git refs migrate --ref-format=files", "git pack-refs --all", "git gc -q",
        f"git config lab.n {n}", "git config --unset lab.n", f"git notes add -f -m n{n}", "git bisect start HEAD HEAD~2", "git bisect reset",
        "git remote add origin . && git fetch -q origin && git remote set-head origin main", "git remote rename origin up", "git remote remove up", "git fetch -q origin",
        f"git symbolic-ref refs/heads/also refs/heads/{x}", "git symbolic-ref -d refs/heads/also", f"printf '*.x text\\n%s eol=crlf\\n' {path} > .gitattributes", f"echo '#!/bin/sh' > .git/hooks/pre-push; chmod +x .git/hooks/pre-push",
    ])


def command(rng: random.Random, named: Path) -> str:
    if rng.random() < 0.35:
        return rarer(rng)
    path, other, inner, n, ignored = rng.choice(PATHS), rng.choice(PATHS), rng.choice(INNER), rng.randrange(999), rng.choice(["v", "*.log", ".env", "d/e", "/a", "k/"])
    folder = os.path.dirname(path) or "."
    return rng.choice([
        f"mkdir -p {folder}; echo {n} > {path}", f"mkdir -p {folder}; echo {n} >> {path}", f"mkdir -p {folder}; printf 'x\\0{n}' > {path}", f"rm -f {path}",
        f"rm -rf {folder if folder != '.' else 'v'}", f"chmod +x {path}", f"ln -sfn {other} l{n % 2}", f"mv {path} {other}",
        # a link and the folder it leads to, in each other's place. A repository inside is mounted in a fork, and does not move
        f"ln -sfn d l{n % 2}", f"test -L l{n % 2} -a ! -e d/m && cp -rL l{n % 2} t && rm l{n % 2} && mv t l{n % 2}", "test ! -L d -a ! -e d/m && rm -rf w && mv d w && ln -s w d", "test -L d -a ! -e w/m && rm d && cp -r w d",
        f"echo '{ignored}' >> .gitignore", f"echo '{ignored}' > .gitignore", "rm -f .gitignore",
        "git add -A", f"git add -f {path}", f"git add -N {path}", f"git rm -q --cached {path}", f"git commit -qm m{n}", f"mkdir -p {folder}; echo {n} > {path}; git add -A; git commit -qm s{n}",
        f"git checkout -qB br{n % 3}", f"git checkout -q br{n % 3}", f"git tag -f t{n % 3}", f"git merge -q br{n % 3}", f"git rebase -q br{n % 3}", "git reset -q --hard",
        "git stash -q", "git stash pop -q", "git stash drop -q",
        f"echo {n} > {named}/p{n % 2}", f"rm -f {named}/p{n % 2}", f"mkdir -p {named}/dir; echo {n} > {named}/dir/q",
        f"mkdir -p {inner} && cd $_ && git init -q . && echo {n} > z && git add -A && git commit -qm in{n}", f"cd {inner} && echo {n} >> z && git commit -qam more{n}", f"rm -rf {inner}",
    ])


class Trial:
    def __init__(self, seed: int):
        self.rng, self.top = random.Random(seed), Path(tempfile.mkdtemp(prefix="labfuzz"))
        self.named = Path(tempfile.mkdtemp(prefix="labfuzz", dir="/tmp"))
        self.work, self.twin, self.twin_named = self.top / "work", self.top / "twin/work", self.top / "twin/named"
        self.work.mkdir()
        self.env = {**{k: v for k, v in os.environ.items() if not k.startswith(("LAB_", "GIT_"))}, "LAB_HOME": str(self.top / "home"), "WIZARD_BIN": str(HERE / "fake_wizard.py"),
                    "LAB_MODEL": "fake", "PYTHONPATH": str(HERE.parent), **{f"GIT_{who}_{what}": to for who in ("AUTHOR", "COMMITTER") for what, to in (("NAME", "t"), ("EMAIL", "t@t"), ("DATE", WHEN))}}

    def remove(self):
        for path in self.top.rglob("work/work"):
            path.chmod(0o700)
        shutil.rmtree(self.top)
        shutil.rmtree(self.named)

    def some(self, least: int, most: int) -> list:
        return [command(self.rng, self.named) for _ in range(self.rng.randint(least, most))]

    def sh(self, line: str, cwd: Path) -> str:
        return subprocess.run(["bash", "-c", line], cwd=cwd, env=self.env, capture_output=True, text=True, stdin=subprocess.DEVNULL).stdout

    def lab(self, *args, ok=(0,)) -> tuple:
        ran = subprocess.run([sys.executable, "-m", "lab", *args], cwd=self.work, env=self.env, capture_output=True, text=True, stdin=subprocess.DEVNULL)
        assert ran.returncode in ok, f"lab {args} gave {ran.returncode}\n{ran.stdout}\n{ran.stderr}"
        return ran.returncode, ran.stderr

    @staticmethod
    def files(root: Path) -> dict:
        found = {str(path.relative_to(root)): path for path in root.rglob("*") if ".git" not in path.relative_to(root).parts}
        return {name: "-> " + os.readlink(path) if path.is_symlink() else (path.read_bytes(), os.access(path, os.X_OK)) for name, path in found.items() if path.is_symlink() or path.is_file()}

    def ignored(self, root: Path, *options) -> set:
        return {path for path in self.sh(" ".join(("git ls-files -zoi --exclude-standard", *options)), root).split("\0") if path}

    def git(self, root: Path) -> str:
        return self.sh("git for-each-ref --format='%(refname) %(objectname) %(symref)'; git symbolic-ref HEAD; git rev-parse HEAD; git ls-files -v -s; git stash list --format='%H %gs'; "
                       "git config --local --list | grep -vi 'repositoryformat\\|refstorage' | sort; ls .git/hooks | grep -v sample; cat .git/info/sparse-checkout", root)

    def all(self) -> tuple:
        return self.files(self.work), self.git(self.work)

    def run(self) -> str:
        script = lambda lines, last: "\n".join([*(f"$ {line}" for line in lines), f"= {last}"])
        self.plan = {"before": self.some(0, 5), "run": self.some(1, 5), "since": self.some(0, 2), "fork": self.some(1, 6), "fork of it": self.some(0, 3)}
        for line in ("git init -qb main; git commit -q --allow-empty -m first", *self.plan["before"]):
            self.sh(line, self.work)
        self.lab("run", script(self.plan["run"], f"{self.named}/p0 {self.named}/p1 {self.named}/dir"))
        for line in self.plan["since"]:
            self.sh(line, self.work)
        before, named, hidden = self.all(), self.files(self.named), self.ignored(self.work)
        old = [path for path in INNER if (self.work / path / ".git").exists()]
        shared = (self.named / "dir").is_dir()  # the real one for a fork too
        shutil.copytree(self.work, self.twin, symlinks=True)
        self.sh("git update-index -q --refresh", self.twin)  # its files have other times, which `git sparse-checkout` takes for edits
        shutil.copytree(self.named, self.twin_named, symlinks=True)

        self.lab("fork", "r1", "--say", script(self.plan["fork"], "y"))
        if self.plan["fork of it"]:
            old += [path for path in INNER if (self.top / "home/runs/r2/files" / path / ".git").exists()]  # what is done in one that was there stays in the fork
            self.lab("fork", "r2", "--say", script(self.plan["fork of it"], "z"))
            if self.lab("apply", "r3", ok=(0, 2))[0]:
                return "refused inside"
        assert self.all() == before, "a fork changed the original"
        assert shared or self.files(self.named) == named, "a fork changed a file in /tmp"
        named = self.files(self.named)
        code, said = self.lab("apply", "r2", ok=(0, 2))
        if code:
            assert (*self.all(), self.files(self.named)) == (*before, named), "apply refused, but wrote"
            return f"refused: {said.splitlines()[0]}"
        for line in self.plan["fork"] + self.plan["fork of it"]:
            self.sh(line.replace(str(self.named), str(self.twin_named)), self.twin)

        after, want = self.all(), (self.files(self.twin), self.git(self.twin))
        skip = hidden | self.ignored(self.twin) | self.ignored(self.work)
        aside = (*(f"{inner}/" for inner in old), *(path for path in self.ignored(self.twin, "--directory") if path.endswith("/")))
        wrong = {path: (after[0].get(path), want[0].get(path)) for path in {*after[0], *want[0]} - skip
                 if after[0].get(path) != want[0].get(path) and not path.startswith(aside)}
        assert not wrong, f"files, as they are and as they should be: {wrong}"
        assert not (lost := {path for path in hidden & before[0].keys() & want[0].keys() if path not in after[0]}), f"ignored files are gone: {lost}"
        if any(not (self.twin / path).exists() for path in old):  # mounted in the fork, which can empty it and not remove it, so its git still lists it
            return "a repository inside is gone"
        assert after[1] == want[1], f"git, as it is and as it should be:\n{after[1]}\n{want[1]}"
        assert self.files(self.named) == self.files(self.twin_named), f"in /tmp: {self.files(self.named)}, not {self.files(self.twin_named)}"
        hidden = tuple(self.ignored(self.twin, "--directory"))
        for path in INNER:
            if path not in old and (self.twin / path / ".git").exists() and not f"{path}/".startswith(hidden):
                assert (self.work / path / ".git").exists() and self.git(self.work / path) == self.git(self.twin / path), f"the repository in {path} is another"
        if self.rng.random() < 0.5:  # what only undo would need is not git's to keep
            self.sh("git reflog expire --expire=now HEAD $(git for-each-ref --format='%(refname)' refs/heads); git gc -q --prune=now", self.work)
        self.lab("apply", "r2", "--undo", ok=(0, 2) if after == before else (0,))
        assert (*self.all(), self.files(self.named)) == (*before, named), f"undo left {self.all()}, not {before}"
        return "the same"


def trial(seed: int) -> str:
    """What came of it. An AssertionError says what went wrong and with what commands."""
    one = Trial(seed)
    try:
        return one.run()
    except AssertionError as error:
        raise AssertionError(f"seed {seed}: {error}\n{one.plan}") from None
    finally:
        one.remove()


if __name__ == "__main__":
    counts = Counter()
    for seed in range(*map(int, sys.argv[1:])):
        try:
            counts[trial(seed)] += 1
        except AssertionError as error:
            counts["wrong"] += 1
            print(error, flush=True)
    print(dict(counts))
    sys.exit(1 if counts["wrong"] else 0)
