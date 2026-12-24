import random


def small(seed):
    r = random.Random(seed)
    cap = r.choice([64, 300, 1000, 5000, 20000, 1 << 40])
    huge = cap > 20000
    top = 4000 if huge else cap
    tags = ["x", "y", "z", "-"]
    out, n = [f"ARENA {cap}"], 0
    ids = []

    def size():
        k = r.random()
        if k < .02:
            return r.choice([0, -1, cap + 1])
        return r.randint(1, max(1, top // r.choice([2, 6, 12, 40])))

    align = lambda: r.choice([1, 1, 2, 4, 8, 16, 64, 256, 4096]) if r.random() > .02 else r.choice([0, 3, 8192])
    for _ in range(r.randint(20, 700)):
        k = r.choices("afrptgqsz", [30, 16, 18, 4, 4, 5, 8, 8, 1])[0]
        old = r.choice(ids[-25:] if r.random() < .8 else ids) if ids and r.random() > .03 else 10 ** 6
        if k == "a":
            n += 1
            i = old if ids and r.random() < .06 else (n if r.random() > .01 else 0)
            tag = r.choice(tags[:3] + [""])
            out.append(f"a {i} {size()} {align()} {tag}".rstrip())
            ids.append(i)
        elif k == "f":
            out.append(f"f {old}")
        elif k == "r":
            out.append(f"r {old} {size()}")
        elif k == "p":
            out.append("p " + r.choice(["first", "best", "worst", "best", "worst", "next"]))
        elif k in "tg":
            out.append(f"{k} {r.choice(tags)}")
        elif k == "q":
            out.append(f"q {r.randint(-2, top + 2)}")
        elif k == "s":
            out.append("s")
        else:
            out.append(r.choice(["", "a 1", "f x", "r 1", "bogus", "s now"]))
    return ("\n".join(out) + "\n").encode()


def big(name):
    r = random.Random(name)
    out, n = [], 0

    def alloc(size, align=1, tag=""):
        nonlocal n
        n += 1
        out.append(f"a {n} {size} {align} {tag}".rstrip())
        return n

    cap = 1 << 40
    if name == "churn":
        live = []
        while len(out) < 200000:
            k = r.random()
            if k < .5 or len(live) < 1000:
                live.append(alloc(r.randint(1, 200), r.choice([1, 8, 16]), "t%d" % r.randrange(50)))
            else:
                i = live.pop(r.randrange(len(live)))
                out.append(f"f {i}" if k < .85 else f"q {r.randrange(8000000)}")
                if k >= .85:
                    live.append(i)
    elif name in ("misfit_first", "misfit_best", "misfit_worst"):
        # many holes big enough by size but not once aligned
        cap = 30000 * 8192 + 100000
        holes = []
        for _ in range(30000):
            alloc(1)
            holes.append(alloc(4096))
            alloc(4095)
        for i in holes:
            out.append(f"f {i}")
        out.append("p " + name.split("_")[1])
        while len(out) < 200000:
            i = alloc(r.randint(3000, 4096), r.choice([4096, 4096, 2048]))
            if r.random() < .3:
                out.append(f"f {i}")
    elif name == "resize":
        live = [alloc(16, 8) for _ in range(40000)]
        while len(out) < 200000:
            k = r.random()
            i = r.choice(live)
            if k < .7:
                out.append(f"r {i} {r.randint(1, 80)}")
            elif k < .85:
                out.append("s")
            else:
                out.append(f"q {r.randrange(3000000)}")
    elif name == "tags":
        t = 0
        while len(out) < 200000:
            t += 1
            for _ in range(30):
                alloc(r.randint(1, 100), 4, "g%d" % t)
            out.append(f"g g{r.randint(1, t)}")
            out.append(f"s")
            if r.random() < .4:
                out.append(f"t g{r.randint(1, t)}")
    return ("\n".join([f"ARENA {cap}"] + out) + "\n").encode()


BIG = ["misfit_first", "misfit_best", "misfit_worst", "churn", "resize", "tags"]
