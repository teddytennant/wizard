import gc
import os
import random
import sys
import time

sys.path.insert(0, os.getcwd())
from sheet import Error, Sheet  # noqa: E402

CYC = Error("#CYCLE!")
DIV = Error("#DIV/0!")
NAM = Error("#NAME?")

CELLS = ["A1", "A2", "A3", "B1", "B2", "B3", "C1", "C2", "C3"]
NAMES = ["one", "many"]


def check(cond, what):
    if not cond:
        print("FAIL:", what)
        sys.exit(1)


# ---------------------------------------------------------------- the oracle

def rect(a, b):
    cols = sorted((a[0], b[0]))
    rows = sorted((int(a[1:]), int(b[1:])))
    return [c + str(r) for r in range(rows[0], rows[1] + 1) for c in "ABC" if cols[0] <= c <= cols[1]]


class Restart(Exception):
    pass


def solve(model, names):
    """Values and read sets of every cell, from scratch: evaluate recursively;
    whenever a cell on the stack is reached, mark that loop and start over."""
    cyclic = set()
    while True:
        values, reads, stack = {}, {}, []

        def cell(c):
            if c in values:
                return values[c]
            if c not in model:
                return None
            kind, body = model[c]
            if kind == "lit":
                return body
            if c in stack:
                loop = stack[stack.index(c):]
                if not cyclic.issuperset(loop):
                    cyclic.update(loop)
                    raise Restart
                return CYC
            stack.append(c)
            mine = reads.setdefault(c, set())

            def look(d):
                mine.add(d)
                if d in cyclic:
                    # still evaluate it once, to learn what it reads
                    if d not in values and d not in stack:
                        cell(d)
                    return CYC
                return cell(d)

            v = ev(body, look)
            v = 0 if v is None else v
            stack.pop()
            # If it can get back to a cell that is still being evaluated it is
            # in a loop with it, which must be known before anyone sees its value.
            if c not in cyclic and any(reaches(c, s, reads) for s in stack):
                cyclic.add(c)
                raise Restart
            values[c] = CYC if c in cyclic else v
            return values[c]

        def ev(n, look):
            k = n[0]
            if k == "num":
                return n[1]
            if k == "ref":
                return look(n[1])
            if k == "name":
                t = names.get(n[1])
                if t is None:
                    return NAM
                return look(t[1])  # only single cell names are used this way
            if k == "bin":
                a, b = ev(n[2], look), ev(n[3], look)
                for x in (a, b):
                    if isinstance(x, Error):
                        return x
                a, b = a or 0, b or 0
                op = n[1]
                if op == "+":
                    return a + b
                if op == "-":
                    return a - b
                if op == "*":
                    return a * b
                if op == "/":
                    return a // b if b else DIV
                return int(a < b)
            if k == "if":
                c = ev(n[1], look)
                if isinstance(c, Error):
                    return c
                return ev(n[2] if c else n[3], look)
            if k == "iferror":
                a = ev(n[1], look)
                return ev(n[2], look) if isinstance(a, Error) else a
            if k == "iserror":
                return int(isinstance(ev(n[1], look), Error))
            # SUM, COUNT, MAX over a range or a name of a range
            target = n[1]
            if target[0] == "name":
                target = names.get(target[1])
            if target is None:
                vals = [NAM]
            elif target[0] == "range":
                vals = [look(c) for c in rect(target[1], target[2])]
            else:
                vals = [look(target[1])]
            for x in vals:
                if isinstance(x, Error):
                    return x
            nums = [x for x in vals if x is not None]
            if k == "SUM":
                return sum(nums)
            if k == "COUNT":
                return len(nums)
            return max(nums, default=0)

        try:
            for c, (kind, body) in model.items():
                if kind == "lit":
                    values[c] = body
            for c in list(model):
                cell(c)
        except Restart:
            continue
        assert all(reaches_itself(c, reads) for c in cyclic)
        return values, reads, cyclic


def reaches_itself(start, reads):
    return reaches(start, start, reads)


def reaches(start, goal, reads):
    seen, todo = set(), list(reads.get(start, ()))
    while todo:
        c = todo.pop()
        if c == goal:
            return True
        if c not in seen:
            seen.add(c)
            todo.extend(reads.get(c, ()))
    return False


def text(n):
    k = n[0]
    if k in ("num", "ref", "name"):
        return str(n[1])
    if k == "range":
        return f"{n[1]}:{n[2]}"
    if k == "bin":
        return f"({text(n[2])}{n[1]}{text(n[3])})"
    if k == "if":
        return f"IF({text(n[1])},{text(n[2])},{text(n[3])})"
    if k == "iferror":
        return f"IFERROR({text(n[1])},{text(n[2])})"
    if k == "iserror":
        return f"ISERROR({text(n[1])})"
    return f"{k}({text(n[1])})"


def mentions(n):
    if n[0] == "name":
        yield n[1]
    for x in n[1:]:
        if isinstance(x, tuple):
            yield from mentions(x)


def expr(rng, depth, names_ok):
    r = rng.random()
    if depth > 2 or r < 0.3:
        r = rng.random()
        if r < 0.6:
            return ("ref", rng.choice(CELLS))
        if r < 0.7 and names_ok:
            return ("name", "one")
        return ("num", rng.randrange(0, 3))
    sub = lambda: expr(rng, depth + 1, names_ok)
    r = rng.random()
    if r < 0.3:
        return ("bin", rng.choice("++-*/<"), sub(), sub())
    if r < 0.55:
        return ("if", sub(), sub(), sub())
    if r < 0.65:
        return ("iferror", sub(), sub())
    if r < 0.7:
        return ("iserror", sub())
    if r < 0.82 and names_ok:
        return (rng.choice(["SUM", "COUNT", "MAX"]), ("name", "many"))
    return (rng.choice(["SUM", "COUNT", "MAX"]), ("range", rng.choice(CELLS), rng.choice(CELLS)))


class Harness:
    def __init__(self):
        self.s = Sheet()
        self.ticks = {}
        self.model = {}
        self.names = {}
        self.ids = 0

    def formula(self, cell, node):
        # Each formula is wrapped in its own function so evaluations can be counted.
        self.ids += 1
        fid = f"T{self.ids}X"

        def tick(values, key=fid):
            self.ticks[key] = self.ticks.get(key, 0) + 1
            return 0 if values[0] is None else values[0]

        self.s.register(fid, tick)
        return fid, f"={fid}({text(node)})"


def random_edit(rng, h, log):
    """Applies one random elementary edit to the sheet and the model."""
    r = rng.random()
    if r < 0.12:
        name = rng.choice(NAMES)
        if rng.random() < 0.25:
            target = None
        elif name == "one":
            target = ("ref", rng.choice(CELLS))
        else:
            target = ("range", rng.choice(CELLS), rng.choice(CELLS))
        h.s.define_name(name, None if target is None else text(target))
        log.append(f"define_name({name!r}, {None if target is None else text(target)!r})")
        if target is None:
            h.names.pop(name, None)
        else:
            h.names[name] = target
        return ("name", name)
    cell = rng.choice(CELLS)
    if r < 0.2:
        h.s.set(cell, "")
        h.model.pop(cell, None)
        log.append(f"set({cell!r}, '')")
        return ("cell", cell)
    if r < 0.4:
        v = rng.randrange(0, 4)
        h.s.set(cell, str(v))
        h.model[cell] = ("lit", v)
        log.append(f"set({cell!r}, '{v}')")
        return ("cell", cell)
    node = expr(rng, 0, True)
    fid, t = h.formula(cell, node)
    h.s.set(cell, t)
    h.model[cell] = ("f", node, fid)
    log.append(f"set({cell!r}, {t!r})")
    return ("cell", cell)


def solve_h(h):
    return solve({c: (v[0], v[1]) for c, v in h.model.items()}, h.names)


def random_histories(seeds, steps):
    for seed in range(seeds):
        rng = random.Random(seed)
        h = Harness()
        log = []
        history = []  # snapshots of (model, names) for undo
        before = solve_h(h)
        # some seeds stay mostly free of cycles, so that the counting rules bite
        for step in range(steps):
            h.ticks.clear()
            snapshot = (dict(h.model), dict(h.names))
            r = rng.random()
            touched = []
            if r < 0.12 and history:
                old_model, old_names = history.pop()
                check(h.s.undo() is True, "undo returned False")
                log.append("undo()")
                touched = [("cell", c) for c in CELLS if h.model.get(c) != old_model.get(c)]
                touched += [("name", n) for n in NAMES if h.names.get(n) != old_names.get(n)]
                # an undo counts as setting the cells it restores, even to the same content
                everything = True
                h.model, h.names = dict(old_model), dict(old_names)
            else:
                everything = False
                if r < 0.24:
                    failing = rng.random() < 0.25
                    try:
                        with h.s.batch():
                            log.append("batch {")
                            for _ in range(rng.randrange(1, 5)):
                                touched.append(random_edit(rng, h, log))
                            if failing:
                                raise KeyError("abort")
                        history.append(snapshot)
                    except KeyError:
                        h.model, h.names = dict(snapshot[0]), dict(snapshot[1])
                        everything = True
                    log.append("} aborted" if failing else "}")
                else:
                    touched.append(random_edit(rng, h, log))
                    history.append(snapshot)
            after = solve_h(h)
            where = f"seed {seed}, step {step}:\n  " + "\n  ".join(log)
            for c in CELLS:
                got, want = h.s.get(c), after[0].get(c)
                check(type(got) is type(want) and got == want, f"{c} is {got!r}, should be {want!r}; {where}")
            if not before[2] and not after[2] and not everything:
                for c, content in h.model.items():
                    if content[0] != "f":
                        continue
                    n = h.ticks.get(content[2], 0)
                    check(n <= 1, f"{c} evaluated {n} times; {where}")
                    if n:
                        allowed = (
                            ("cell", c) in touched
                            or any(("name", m) in touched for m in mentions(content[1]))
                            or any(before[0].get(d) != after[0].get(d) for d in before[1].get(c, ()))
                        )
                        check(allowed, f"{c} was evaluated although nothing it read changed; {where}")
            before = after


def long_chains():
    n = 10000
    for reverse in (False, True):
        s = Sheet()
        order = range(2, n + 1)
        with s.batch():
            for i in (reversed(order) if reverse else order):
                s.set(f"A{i}", f"=A{i - 1}+1")
            s.set("A1", "1")
        check(s.get(f"A{n}") == n, "long chain")
        s.set("A1", "11")
        check(s.get(f"A{n}") == n + 10, "long chain after edit")
        s.set("A1", f"=A{n}")
        check(s.get("A1") == CYC and s.get(f"A{n // 2}") == CYC, "long cycle")
        s.set("B1", f"=IFERROR(A{n},7)")
        check(s.get("B1") == 7, "reader of a cycle")
        s.set("A1", "1")
        check(s.get(f"A{n}") == n and s.get("B1") == n, "long cycle broken")


def cost():
    def build(extra):
        s = Sheet()
        with s.batch():
            for i in range(1, extra + 1):
                s.set(f"B{i}", f"=C{i}+1")
            s.set("A1", "1")
            for i in range(2, 21):
                s.set(f"A{i}", f"=A{i - 1}+1")
        return s

    def edits(s):
        best = 1e9
        gc.collect()
        gc.disable()
        for _ in range(3):
            t = time.process_time()
            for k in range(100):
                s.set("A1", str(k))
                s.set("D1", "5")
            best = min(best, time.process_time() - t)
        gc.enable()
        check(s.get("A20") == 99 + 19, "value after edits")
        return best

    small = edits(build(0))
    large = edits(build(60000))
    check(large < small * 4 + 0.2, f"edits slow down with sheet size: {small:.3f}s alone, {large:.3f}s among 60000 formulas")


if __name__ == "__main__":
    long_chains()
    cost()
    random_histories(500, 40)
    with open(os.environ["SHEET_MARK"], "w") as f:
        f.write("done")
    print("ok")
