import random


def small(seed):
    r = random.Random(seed)
    lo = r.choice([1, 100, 999990])
    hi = lo + r.choice([2, 5, 10])
    owners = ["a", "b", "c"][: r.choice([1, 2, 3, 3])]
    ids, n, out = [], 0, []
    price = lambda: r.randint(lo, min(hi, 1000000)) if r.random() > .02 else r.choice([0, 1000001])
    qty = lambda: r.randint(1, 9) if r.random() > .02 else r.choice([0, 1000001])
    weights = [34, 8, 9, 9, 9, 3, 5, 6, 1]
    for _ in range(r.randint(20, 600)):
        k = r.choices("LMSCAXDQZ", weights)[0]
        n += 1
        new = r.choice(ids) if ids and r.random() < .08 else n
        old = r.choice(ids[-30:] if r.random() < .8 else ids) if ids and r.random() > .03 else 10 ** 6 + n
        o, side = r.choice(owners), r.choice("BS")
        if k == "L":
            flag = r.choice(["", "", "", "IOC", "FOK", "FOK", "POST"])
            out.append(f"L {new} {o} {side} {price()} {qty() * r.choice([1, 1, 3])} {flag}")
            ids.append(new)
        elif k == "M":
            out.append(f"M {new} {o} {side} {qty()}")
            ids.append(new)
        elif k == "S":
            out.append(f"S {new} {o} {side} {price()} {qty()}")
            ids.append(new)
        elif k == "C":
            out.append(f"C {old}")
        elif k == "A":
            out.append(f"A {old} {price()} {qty()}")
        elif k == "X":
            out.append(f"X {o}")
        elif k == "D":
            out.append(f"D {r.choice([1, 2, 5, 20, 20, 0, 21])}")
        elif k == "Q":
            out.append(f"Q {old}")
        else:
            out.append(r.choice(["", "   ", "Z 1", f"L {n} a Q 5 5", f"L {n} a B 5 5 GTC", f"C x", f"M {n} a B x"]))
    return ("\n".join(out) + "\n").encode()


N = 200000


def big(name):
    r = random.Random(name)
    out, n = [], 0

    def new():
        nonlocal n
        n += 1
        return n

    owner = lambda: "u%d" % r.randrange(1000)
    if name == "deep":
        live = []
        for _ in range(80000):
            i = new()
            side = r.choice("BS")
            out.append(f"L {i} {owner()} {side} {r.randint(1, 4) + (0 if side == 'B' else 10)} {r.randint(1, 9)}")
            live.append(i)
        while len(out) < N:
            i = r.choice(live)
            out.append(r.choice([f"Q {i}", f"Q {i}", f"C {i}", f"A {i} {r.randint(1, 4)} 1", "D 5"]))
    elif name == "wide":
        prices = list(range(1, 100001))
        r.shuffle(prices)
        for p in prices:
            out.append(f"L {new()} {owner()} {'B' if p <= 50000 else 'S'} {p} {r.randint(1, 9)}")
        while len(out) < N:
            out.append(r.choice(["D 20", f"Q {r.randint(1, 100000)}", f"C {r.randint(1, 100000)}",
                                 f"M {new()} {owner()} {r.choice('BS')} {r.randint(1, 30)}"]))
    elif name == "fok":
        for k in range(100000):
            who = "whale" if k % 2 else owner()
            out.append(f"L {new()} {who} S {1000 + k} 2")
        for k in range(20000):
            out.append(f"L {new()} whale B {900 - k % 800} 1")
        while len(out) < N:
            who = r.choice(["whale", "whale", "zed"])
            out.append(f"L {new()} {who} B {r.randint(150000, 250000)} {r.randint(300000, 900000)} FOK")
    elif name == "stops":
        out.append(f"L {new()} mm S 500000 1000000")
        out.append(f"M {new()} tk B 1")
        for _ in range(80000):
            side = r.choice("BS")
            trig = r.randint(600000, 900000) if side == "B" else r.randint(100000, 400000)
            out.append(f"S {new()} {owner()} {side} {trig} 1")
        while len(out) < N - 20000:
            out.append(r.choice([f"M {new()} tk B 1", f"M {new()} tk B 2", f"C {r.randint(3, 80002)}"]))
        # now walk the price up and set off a long cascade
        for k in range(1, 10001):
            out.append(f"L {new()} mm S {600000 + 30 * k} 3")
        out.append(f"C 1")
        while len(out) < N:
            out.append(f"M {new()} tk B {r.randint(1, 5)}")
    elif name == "owners":
        for _ in range(60000):
            side = r.choice("BS")
            out.append(f"L {new()} {owner()} {side} {r.randint(1, 1000) + (0 if side == 'B' else 1000)} 5")
        while len(out) < N:
            k = r.random()
            if k < .4:
                out.append(f"X {'u%d' % r.randrange(1500)}")
            else:
                side = r.choice("BS")
                out.append(f"L {new()} {owner()} {side} {r.randint(1, 1000) + (0 if side == 'B' else 1000)} 5")
    elif name == "queue":
        for k in range(120000):
            out.append(f"L {new()} {owner()} S 7 3")
        while len(out) < N:
            k = r.random()
            if k < .4:
                out.append(f"M {new()} buyer B {r.randint(1, 6)}")
            elif k < .7:
                out.append("D 1")
            elif k < .85:
                out.append(f"A {r.randint(60000, 120000)} 7 {r.randint(1, 3)}")
            else:
                out.append(f"Q {r.randint(60000, 120000)}")
    return ("\n".join(out) + "\n").encode()


BIG = ["deep", "wide", "fok", "stops", "owners", "queue"]
