import os
import re
import sys

NUM = re.compile(r"[ \t]*[+-]?(\d+(\.\d*)?|\.\d+)([eE][+-]?\d+)?")


def num(s):
    """awk's string to number conversion: longest numeric prefix."""
    m = NUM.match(s)
    return float(m.group()) if m else 0.0


def looks(s):
    m = NUM.match(s)
    return bool(m) and not s[m.end():].strip()


def fmt(x):
    """how awk prints a number."""
    return str(int(x)) if x == int(x) else "%.6g" % x


def greater(field, n):
    return num(field) > n if looks(field) else field > fmt(n)


def fields(line):
    return [f for f in re.split(r"[ \t]+", line) if f]


def main(argv):
    if len(argv) < 2:
        print("usage: report.py ACCOUNTS LOG...", file=sys.stderr)
        return 2
    for path in argv:
        if not os.access(path, os.R_OK):
            print(f"report.py: cannot read {path}", file=sys.stderr)
            return 1

    seen = {}
    for path in argv[1:]:
        text = open(path, newline="").read().replace("\r", "") + "\n"
        for line in text.split("\n"):
            f = fields(line)
            if len(f) < 7 or f[0].startswith("#"):
                continue
            f[3] = f[3].upper()
            p = re.sub(r"\?.*", "", f[4], count=1)
            p = re.sub(r"/[0-9]+", "/:id", p)
            p = re.sub(r"/$", "", p)
            f[4] = p or "/"
            seen.setdefault(f[0], f)
    reqs = [seen[k] for k in sorted(seen)]
    for f in reqs:
        if len(f) == 7:
            f.append("")

    totals = {}
    for f in reqs:
        t = totals.setdefault(f[2], dict(n=0, kib=0, err=0, lim=0, slow=0, worst=None, ms=0.0))
        t["n"] += 1
        t["kib"] += int((num(f[6]) + 1023) / 1024)
        status = int(f[5])
        if status >= 500:
            t["err"] += 1
        elif status == 429:
            t["lim"] += 1
        lat = f[7]
        if greater(lat, 1000):
            t["slow"] += 1
        w = t["worst"]
        if w is None:
            # against an unset variable awk compares as numbers when it can
            bigger = num(lat) > 0 if looks(lat) else lat > ""
        elif looks(lat) and looks(w):
            bigger = num(lat) > num(w)
        else:
            bigger = lat > w
        if bigger:
            t["worst"] = lat
        t["ms"] += num(lat)

    accounts = []
    for line in open(argv[0], newline="").read().split("\n"):
        f = fields(line)
        if line.startswith("#") or len(f) < 3:
            continue
        accounts.append([f[0], f[1], f[2].lower(), fmt(num(f[3] if len(f) > 3 else ""))])
    accounts.sort(key=lambda a: a[0])

    base = {"pro": 49, "ent": 499}
    quota = {"free": 1000, "pro": 5000, "ent": 100000}
    price = {"free": 0, "pro": 0.00125, "ent": 0.000625}
    out = ["== accounts =="]
    revenue = volume = 0.0
    for key, name, plan, disc in accounts:
        t = totals.get(key)
        if t:
            row = [str(t["n"]), str(t["kib"]), str(t["err"]), str(t["lim"]), str(t["slow"]),
                   t["worst"] or "", fmt(t["ms"] / t["n"])]
            # an empty value collapses in the space separated intermediate file
            row = [v for v in row if v]
            row += ["-"] * (7 - len(row))
        else:
            row = ["-"] * 7
        n, used, err, lim, slow, worst, avg = row
        if plan not in quota:
            plan = "free"
        used_n = 0.0 if used == "-" else num(used)
        over = max(used_n - quota[plan], 0)
        due = max((base.get(plan, 0) + over * price[plan]) * (1 - num(disc) / 100), 0)
        worst = "none" if worst == "-" else worst
        out.append("%-12.12s %-5s req=%d kib=%d err=%d limited=%d slow=%d worst=%s avg=%d due=%.2f"
                   % (name, plan, num(n), used_n, num(err), num(lim), num(slow), worst,
                      int(num(avg) + 0.5), due))
        revenue += due
        volume += used_n
    out.append(f"accounts: {len(accounts)}")
    out.append(f"kib: {fmt(volume) if accounts else ''}")
    out.append(f"revenue: {fmt(revenue) if accounts else ''}")

    out += ["", "== top paths =="]
    paths = {}
    for f in reqs:
        paths[f"{f[3]} {f[4]}"] = paths.get(f"{f[3]} {f[4]}", 0) + 1
    lines = sorted(("%7d %s" % (c, p) for p, c in paths.items()),
                   key=lambda s: (int(s[:7]), s), reverse=True)
    for line in lines[:8]:
        c, method, path = line.split()
        out.append("%5d %s %s" % (int(c), method, path))

    out += ["", "== slowest =="]

    def general(s):
        return (1, num(s)) if NUM.match(s) else (0, 0.0)

    order = sorted(reqs, key=lambda f: (f[1], " ".join(f) if f[7] else " ".join(f[:7])))
    order.sort(key=lambda f: general(f[7]), reverse=True)
    for f in order[:5]:
        out.append(f"{f[1]} {f[2]} {f[4]} {f[7]}")

    out += ["", "== unknown keys =="]
    counts = {}
    for f in reqs:
        counts[f[2]] = counts.get(f[2], 0) + 1
    known = {a[0] for a in accounts}
    unknown = sorted((k for k in counts if k not in known), reverse=True)
    unknown.sort(key=lambda k: counts[k])
    out.append(",".join(f"{k}:{counts[k]}" for k in unknown))

    out += ["", "== days =="]
    days = {}
    for f in reqs:
        d = days.setdefault(f[1][:10], [0, 0.0, 0])
        d[0] += 1
        d[1] += num(f[6])
        if not f[5].startswith("2"):
            d[2] += 1
    for day in sorted(days):
        count, total, bad = days[day]
        out.append(f"{day} {count} {fmt(total)} {fmt(bad / count)}")

    print("\n".join(out))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
