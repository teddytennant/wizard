import random

LABELS = ["a", "b", "c", "d", "e", "f"]


def text(lines):
    return ("\n".join(lines) + "\n").encode()


def small(seed):
    r = random.Random(seed)
    labels = LABELS[: r.choice([0, 1, 2, 3])]
    pick = lambda p: ",".join(x for x in labels if r.random() < p) or "-"
    out = [f"worker w{i} {pick(.6)}" for i in r.sample(range(12), r.randint(0, 5))]
    groups = ["g1", "g2", "g3"]
    for g in groups[:2]:
        if r.random() < .8:
            out.append(f"limit {g} {r.choice([0, 1, 1, 2, 3])}")
    names = []
    spread = r.choice([3, 10, 40])
    for _ in range(r.randint(1, 40)):
        name = "j%d" % r.randrange(200)
        line = f"job {name} at={r.randrange(spread)} dur={r.randint(1, 8)}"
        if r.random() < .6:
            line += f" pri={r.randint(-4, 6)}"
        if labels and r.random() < .5:
            line += f" needs={pick(.4)}"
        if r.random() < .4:
            line += f" group={r.choice(groups)}"
        if names and r.random() < .55:
            line += " after=" + ",".join(r.choice(names[-8:]) for _ in range(r.randint(1, 3)))
        out.append(line)
        names.append(name)
    for _ in range(r.choice([0, 0, 1, 2, 4])):
        out.append(f"cancel {r.randrange(spread * 3)} {r.choice(names + ['nobody'])}")
    for _ in range(r.choice([0, 0, 1, 2])):
        out.append(f"retire {r.randrange(spread * 3)} w{r.randrange(12)}")
    if r.random() < .2:
        out.append(r.choice(["job x at=1", "job y at=0 dur=0", "bogus", "# note", "", "job z at=0 dur=1 after=q",
                             "worker", "limit g1 -1", "cancel -1 j1"]))
    if r.random() < .15:
        out.append(f"limit g1 {r.randint(0, 2)}")
    return text(out)


def big(name):
    r = random.Random(name)
    out = []
    if name == "chains":
        out += [f"worker w{i}" for i in range(4)]
        for i in range(20000):
            after = f" after=c{i - 1},c{i - 2}" if i > 1 else ""
            out.append(f"job c{i} at=0 dur=1 pri={r.randrange(100)}{after}")
        for i in range(10000):
            out.append(f"job s{i} at={i} dur=2 pri={r.randrange(100)}")
        out.append("cancel 9000 c15000")
    elif name == "sparse":
        out += [f"worker w{i}" for i in range(50)]
        for i in range(50000):
            out.append(f"job s{i} at={i * 19997} dur={r.randint(1, 100000)} pri={r.randrange(5)}")
    elif name == "backlog":
        out += [f"worker w{i}" for i in range(8)]
        for i in range(50000):
            out.append(f"job b{i} at={i // 20} dur={r.randint(1, 3)} pri={r.randrange(1000)}")
        for i in range(100):
            out.append(f"cancel {i * 37 + 5} b{r.randrange(50000)}")
    elif name == "groups":
        out += [f"worker w{i}" for i in range(500)]
        for g in range(3000):
            out.append(f"limit g{g} 1")
        for i in range(45000):
            out.append(f"job q{i} at={i % 100} dur={r.randint(20, 60)} pri={r.randrange(50)} group=g{int(r.random() ** 3 * 3000)}")
    elif name == "labels":
        for i in range(1000):
            have = [x for x in LABELS[:5] if r.random() < .5] + (["f"] if i == 997 else [])
            out.append(f"worker w{i} {','.join(have) or '-'}")
        for i in range(30000):
            out.append(f"job rare{i} at=0 dur=1 pri=5 needs=f")
        for i in range(20000):
            needs = ",".join(x for x in LABELS[:5] if r.random() < .3) or "-"
            out.append(f"job n{i} at={i // 4} dur={r.randint(1, 300)} needs={needs}")
        for i in range(100):
            out.append(f"retire {r.randrange(5000)} w{r.randrange(990)}")
    return text(out)


BIG = ["sparse", "backlog", "groups", "labels", "chains"]
