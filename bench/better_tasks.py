"""Standalone repair tasks: name -> (prompt, solution.py starter, external test script)."""

TASKS = {}

TASKS["frames"] = (
    """Repair decode(chunks, limit=4096) in solution.py (stdlib only). Return a lazy
iterator of bytes payloads. The input is a one-pass iterable of arbitrary bytes
chunks, possibly empty. Frames are concatenated: two-byte unsigned big-endian
payload length, payload (possibly empty), then one byte equal to sum(payload)
modulo 256. Yield each verified frame before reading another chunk or validating
the next frame. Raise ValueError on a bad checksum, on any incomplete frame at
EOF, or as soon as a length exceeds the inclusive limit (don't read the body).""",
    r"""def decode(chunks, limit=4096):
    pending = bytearray()
    for chunk in chunks:
        pending.extend(chunk)
        if len(pending) < 3:
            continue
        length = int.from_bytes(pending[:2], "big")
        if length >= limit:
            raise ValueError("too long")
        if len(pending) >= length + 3:
            payload = pending[2:2 + length]
            if sum(payload) != pending[2 + length]:
                raise ValueError("checksum")
            del pending[:3 + length]
            if payload:
                yield bytes(payload)
""",
    r"""import unittest
from solution import decode


def frame(data):
    return len(data).to_bytes(2, "big") + data + bytes([sum(data) % 256])


class Frames(unittest.TestCase):
    def test_boundaries(self):
        expected = [b"cat", b"", b"\xff\x02", b"end"]
        wire = b"".join(map(frame, expected))
        for cut in range(len(wire) + 1):
            chunks = iter([wire[:cut], b"", wire[cut:]])
            self.assertEqual(list(decode(chunks)), expected, cut)
        self.assertEqual(list(decode([b"", b""])), [])

    def test_length_and_type(self):
        data = bytes(range(256)) * 16
        chunks = (bytes([b]) for b in frame(data))
        result = list(decode(chunks))
        self.assertEqual(result, [data])
        self.assertIsInstance(result[0], bytes)
        self.assertEqual(list(decode([frame(b"")], limit=0)), [b""])
        larger = data + b"!"
        with self.assertRaises(ValueError):
            list(decode([frame(larger)]))
        self.assertEqual(list(decode([frame(larger)], limit=len(larger))), [larger])

    def test_truncated(self):
        wire = frame(b"abc")
        for end in range(1, len(wire)):
            it = decode([frame(b"ok") + wire[:end], b""])
            self.assertEqual(next(it), b"ok")
            with self.assertRaises(ValueError):
                next(it)

    def test_no_read_ahead(self):
        reads = []
        def chunks():
            reads.append(1)
            yield frame(b"A") + frame(b"B") + b"\x00"
            reads.append(2)
            yield b"\x04"
            self.fail("read past oversized header")

        it = decode(chunks(), limit=3)
        self.assertEqual(reads, [])
        self.assertEqual(next(it), b"A")
        self.assertEqual(next(it), b"B")
        self.assertEqual(reads, [1])
        with self.assertRaises(ValueError):
            next(it)
        self.assertEqual(reads, [1, 2])

    def test_corrupt_frame_after_good_one(self):
        for bad in (b"\x00\x00\x01", b"\x00\x02AB\x00"):
            it = decode([frame(b"first") + bad + frame(b"last")])
            self.assertEqual(next(it), b"first")
            with self.assertRaises(ValueError):
                next(it)


if __name__ == "__main__":
    unittest.main()
""",
)

TASKS["build_waves"] = (
    """Fix build_waves(deps, targets) in solution.py using only the stdlib. deps is
a dict of string job names to lists of prerequisites; targets is an iterable of
names. Return a list of sorted lists: each wave contains ALL remaining jobs whose
prerequisites finished in earlier waves. Include only targets and their transitive
prerequisites, each once; ignore duplicate edges. Don't mutate deps. Raise
KeyError(missing_name) for a reachable unknown job, otherwise ValueError for a
reachable cycle. Ignore unrelated errors. Support chains of 3,000 jobs.""",
    r"""def build_waves(deps, targets):
    done = set()
    waves = []

    def schedule(job):
        if job in done:
            return
        done.add(job)
        for dep in deps.get(job, []):
            schedule(dep)
        waves.append([job])

    for job in targets:
        schedule(job)
    return waves
""",
    r"""import unittest
from copy import deepcopy
from solution import build_waves


class Builds(unittest.TestCase):
    def test_shared_inputs(self):
        deps = {
            "image": ["ui", "api", "ui"], "api": ["db", "lib"],
            "ui": ["lib"], "lib": ["gen", "gen"], "gen": [], "db": [],
            "test": ["db"], "lint": [], "unused": ["missing"], "bad": ["bad"],
        }
        before = deepcopy(deps)
        targets = iter(["image", "lint", "api", "image", "test"])
        expected = [["db", "gen", "lint"], ["lib", "test"], ["api", "ui"], ["image"]]
        self.assertEqual(build_waves(deps, targets), expected)
        self.assertEqual(deps, before)
        self.assertEqual(build_waves(deps, []), [])
        self.assertEqual(build_waves(deps, ["ui"]), [["gen"], ["lib"], ["ui"]])

    def test_no_early_release(self):
        deps = {"a": ["b"], "b": [], "z": [], "x": ["z", "a"], "Z": []}
        self.assertEqual(build_waves(deps, ["x", "Z"]), [["Z", "b", "z"], ["a"], ["x"]])

    def test_unknown(self):
        deps = {"app": ["lib"], "lib": ["gone"], "loop": ["loop"]}
        for roots in (["gone"], ["app"], ["loop", "app"]):
            with self.assertRaises(KeyError) as err:
                build_waves(deps, roots)
            self.assertEqual(err.exception.args, ("gone",))

    def test_cycles(self):
        deps = {"a": ["b"], "b": ["c", "leaf"], "c": ["b"], "leaf": [], "s": ["s"]}
        for job in ("a", "s"):
            with self.assertRaises(ValueError):
                build_waves(deps, ["leaf", job])

    def test_long_chain(self):
        names = [str(i) for i in range(3000)]
        deps = {name: names[i + 1:i + 2] for i, name in enumerate(names)}
        self.assertEqual(build_waves(deps, ["0"]), [[x] for x in reversed(names)])


if __name__ == "__main__":
    unittest.main()
""",
)

TASKS["capped_split"] = (
    """Repair allocate(total, weights, caps) in solution.py (stdlib only). Given an
integer total and two integer lists, return a new list of integers summing to total
in input order. Compute proportional shares by weight. Fix every share >= its cap
at that cap, remove those entries and recompute with the remaining units and
weights; repeat until no cap binds. Then floor the remaining shares and award
leftover units one each by descending fractional part, earlier index winning ties.
Use exact arithmetic. Don't mutate inputs. Raise ValueError for unequal lengths,
nonpositive weights, negative caps or total outside 0..sum(caps).""",
    r"""def allocate(total, weights, caps):
    if total > sum(caps):
        raise ValueError("not enough room")
    weight = sum(weights)
    shares = [total * w / weight for w in weights]
    result = [min(int(share), cap) for share, cap in zip(shares, caps)]
    left = total - sum(result)
    for i in sorted(range(len(result)), key=lambda i: -shares[i]):
        if left and result[i] < caps[i]:
            result[i] += 1
            left -= 1
    return result
""",
    r"""import unittest
from solution import allocate


class Allocation(unittest.TestCase):
    def check(self, total, weights, caps, expected):
        before = weights[:], caps[:]
        result = allocate(total, weights, caps)
        self.assertEqual(result, expected)
        self.assertIsInstance(result, list)
        self.assertTrue(all(type(n) is int for n in result))
        self.assertIsNot(result, weights)
        self.assertIsNot(result, caps)
        self.assertEqual((weights, caps), before)

    def test_rounding(self):
        self.check(13, [1, 2, 3, 4], [20] * 4, [1, 3, 4, 5])
        self.check(5, [3, 1, 3, 1], [99] * 4, [2, 1, 2, 0])
        self.check(2, [1] * 5, [2] * 5, [1, 1, 0, 0, 0])

    def test_reallocate(self):
        self.check(19, [30, 10, 4, 3, 2], [2, 5, 20, 20, 20], [2, 5, 5, 4, 3])
        self.check(15, [3, 9, 2, 6], [10, 2, 10, 4], [5, 2, 4, 4])
        self.check(21, [1, 5, 1, 3, 2], [0, 8, 4, 6, 8], [0, 8, 2, 6, 5])
        self.check(40, [99, 1, 1], [1, 2, 100], [1, 2, 37])

    def test_precision(self):
        n = 10**18
        self.check(1, [n, n + 1], [1, 1], [0, 1])
        self.check(100*n, [n + 1, n - 1], [100*n]*2, [50*n + 50, 50*n - 50])
        self.check(3*n + 2, [1, 1, 1], [2*n]*3, [n + 1, n + 1, n])

    def test_endpoints(self):
        self.check(0, [], [], [])
        self.check(0, [4, 1], [5, 0], [0, 0])
        self.check(10, [4, 1, 3], [0, 7, 3], [0, 7, 3])

    def test_invalid(self):
        for args in [(0, [1], []), (0, [], [0]), (1, [], []), (-1, [1], [1]),
                     (3, [2], [2]), (0, [0], [1]), (1, [-1, 3], [2, 2]),
                     (1, [2, 2], [3, -1])]:
            with self.subTest(args=args), self.assertRaises(ValueError):
                allocate(*args)


if __name__ == "__main__":
    unittest.main()
""",
)

TASKS["bind_sql"] = (
    """Repair bind(sql, params) in solution.py (stdlib only). Scan left to right,
replacing each :name with ? and returning (rewritten_sql, list_of_values) in
occurrence order, including repeats. Names match [A-Za-z_][A-Za-z0-9_]*; take
the longest match. Consume :: literally as a pair. Copy everything else exactly.
Skip substitutions inside single or double quotes (doubled delimiter escapes,
backslash is ordinary), -- comments to LF or EOF, and non-nesting /* */ comments.
Raise ValueError for an unclosed quote or block comment and KeyError(name) for
a missing parameter. params is a dict; leave it unchanged.""",
    r"""import re


def bind(sql, params):
    values = []

    def replace(match):
        values.append(params.get(match.group(1)))
        return "?"

    return re.sub(r":(\w+)", replace, sql), values
""",
    r"""import unittest
from solution import bind


class Bindings(unittest.TestCase):
    def test_occurrences(self):
        params = {"id": 0, "ID": "a'b", "_k2": None, "unused": 7}
        before = params.copy()
        sql = "SELECT :ID, :_k2, :id, :ID WHERE x=:id;"
        self.assertEqual(bind(sql, params),
                         ("SELECT ?, ?, ?, ? WHERE x=?;", ["a'b", None, 0, "a'b", 0]))
        self.assertEqual(params, before)
        self.assertEqual(bind("", {}), ("", []))

    def test_names_and_casts(self):
        sql = ":a::int :::a :9 :é :aé :_ :a2 : ::b ?"
        self.assertEqual(bind(sql, {"a": 3, "_": 0, "a2": 6}),
                         ("?::int ::? :9 :é ?é ? ? : ::b ?", [3, 3, 3, 0, 6]))

    def test_quotes(self):
        prefix = "'can''t :x -- /*' \"it\"\"s :y\" 'a\\' "
        self.assertEqual(bind(prefix + ":ok", {"ok": 1}), (prefix + "?", [1]))
        quoted = "'line\n:x'\"' :a\""
        self.assertEqual(bind(quoted, {}), (quoted, []))

    def test_comments(self):
        block = "/* :x -- '\n /* :y */"
        line = "-- :b ' /*\r\n"
        tail = "-- missing :name \""
        sql = block + ":x" + line + ":y" + tail
        self.assertEqual(bind(sql, {"x": 1, "y": 2}),
                         (block + "?" + line + "?" + tail, [1, 2]))
        self.assertEqual(bind("/**/:x/*:y*/:x", {"x": 8}), ("/**/?/*:y*/?", [8, 8]))

    def test_errors(self):
        with self.assertRaises(KeyError) as err:
            bind(":yes ':skip' :no", {"yes": None})
        self.assertEqual(err.exception.args, ("no",))
        for sql in ("a 'b", '"open', "/*", "/*/", "'" * 3):
            with self.subTest(sql=sql), self.assertRaises(ValueError):
                bind(sql, {})


if __name__ == "__main__":
    unittest.main()
""",
)

TASKS["lease_cache"] = (
    """Fix Cache(capacity) in solution.py (stdlib only). Total stored size must not
exceed capacity. put(key, value, size, ttl, now) inserts or replaces as most
recent, expiring at now + ttl. Remove expired entries before evicting least
recently used entries until it fits. Zero ttl deletes the key; otherwise ignore
oversized puts entirely, even on replacement. get(key, now, default=None) returns
the value (possibly None) and promotes a hit without extending expiry, or returns
default if missing or expired. Expiry is inclusive (now >= deadline). Assume
nondecreasing times, positive sizes and nonnegative capacity and ttl, all integers.""",
    r"""from collections import OrderedDict


class Cache:
    def __init__(self, capacity):
        self.capacity = capacity
        self.entries = OrderedDict()
        self.used = 0

    def put(self, key, value, size, ttl, now):
        self.entries[key] = (value, size, now + ttl)
        self.used += size
        if self.used > self.capacity:
            _, (_, removed, _) = self.entries.popitem(last=False)
            self.used -= removed

    def get(self, key, now, default=None):
        if key not in self.entries:
            return default
        value, size, deadline = self.entries[key]
        if deadline < now:
            del self.entries[key]
            return default
        return value
""",
    r"""import unittest
from solution import Cache


class Leases(unittest.TestCase):
    def test_expiry(self):
        c = Cache(3)
        missing = object()
        c.put("x", None, 1, 5, 10)
        self.assertIsNone(c.get("x", 14, missing))
        self.assertIs(c.get("x", 15, missing), missing)
        self.assertIsNone(c.get("x", 16))
        c.put("y", 0, 3, 1, 16)
        self.assertEqual(c.get("y", 16, 7), 0)
        self.assertEqual(c.get("y", 17, 7), 7)

    def test_expired_behind_live(self):
        c = Cache(6)
        c.put("old", "keep", 3, 20, 0)
        c.put("short", "discard", 2, 1, 1)
        c.put("last", "keep", 1, 10, 1)
        c.put("new", 4, 2, 5, 2)
        self.assertEqual([c.get(k, 2) for k in ("old", "short", "last", "new")],
                         ["keep", None, "keep", 4])

    def test_weighted_eviction(self):
        c = Cache(7)
        for k, size in [("a", 2), ("b", 1), ("c", 2), ("d", 2)]:
            c.put(k, k, size, 20, 0)
        self.assertEqual(c.get("a", 1), "a")
        c.put("e", "e", 4, 20, 1)
        self.assertEqual([c.get(k, 1) for k in "abcde"], ["a", None, None, None, "e"])

    def test_replacement(self):
        c = Cache(5)
        c.put("a", 1, 4, 2, 0)
        c.put("b", 2, 1, 30, 0)
        c.put("a", 3, 1, 20, 1)
        c.put("c", 4, 3, 20, 1)
        c.put("c", 5, 4, 20, 2)
        self.assertEqual([c.get(k, 2) for k in "abc"], [3, None, 5])
        self.assertIsNone(c.get("a", 21))

    def test_expired_key_reused(self):
        c = Cache(4)
        c.put("a", 1, 3, 1, 5)
        c.put("b", 2, 1, 9, 5)
        self.assertIsNone(c.get("a", 6))
        c.put("a", 3, 3, 5, 6)
        c.put("oversized", 4, 5, 1, 7)
        self.assertEqual(c.get("b", 7), 2)
        self.assertEqual(c.get("a", 7), 3)
        self.assertIsNone(c.get("oversized", 7))

    def test_ignored_writes(self):
        c = Cache(2)
        c.put("a", 1, 1, 10, 0)
        c.put("b", 2, 1, 10, 0)
        c.put("b", 3, 5, 10, 1)
        self.assertEqual(c.get("b", 1), 2)
        c.put("a", 4, 3, 10, 2)
        c.put("c", 5, 1, 10, 2)
        self.assertEqual([c.get(k, 2) for k in "abc"], [None, 2, 5])
        c.put("c", 6, 3, 0, 2)
        self.assertIsNone(c.get("c", 2))
        self.assertEqual(c.get("b", 2), 2)
        empty = Cache(0)
        empty.put("a", 1, 1, 1, 0)
        self.assertIsNone(empty.get("a", 0))


if __name__ == "__main__":
    unittest.main()
""",
)

TASKS["stock_moves"] = (
    """Repair transfer(db, moves) in solution.py using sqlite3 and stdlib only. db is
an open SQLite connection with stock(sku TEXT PRIMARY KEY, units INTEGER NOT NULL).
Apply a one-pass iterable of (source_sku, destination_sku, quantity) in order,
subtracting and crediting integer units. Raise ValueError for nonpositive quantity,
identical or unknown SKUs, or insufficient source stock at that step. SKUs are
arbitrary strings. The whole call is atomic: on any error undo its changes and
re-raise, including iterator errors. Preserve any caller transaction and its prior
work on success or failure. If none was active, finish with none active and commit
on success. Leave the connection open.""",
    r"""def transfer(db, moves):
    with db:
        for source, dest, qty in moves:
            if qty < 0:
                raise ValueError("negative quantity")
            db.execute("UPDATE stock SET units = units - ? WHERE sku = ?", (qty, source))
            db.execute("UPDATE stock SET units = units + ? WHERE sku = ?", (qty, dest))
""",
    r'''import sqlite3
import unittest
from solution import transfer


class Transfers(unittest.TestCase):
    def setUp(self):
        self.db = sqlite3.connect(":memory:")
        self.addCleanup(self.db.close)
        self.db.execute("CREATE TABLE stock(sku TEXT PRIMARY KEY, units INTEGER NOT NULL)")
        self.initial = {"A": 8, "B": 0, "C'3": 2}
        self.db.executemany("INSERT INTO stock VALUES (?, ?)", self.initial.items())
        self.db.commit()

    def stock(self):
        return dict(self.db.execute("SELECT sku, units FROM stock"))

    def test_order_and_commit(self):
        transfer(self.db, iter([("A", "B", 8), ("B", "C'3", 6), ("C'3", "A", 7)]))
        self.assertFalse(self.db.in_transaction)
        self.db.rollback()
        self.assertEqual(self.stock(), {"A": 7, "B": 2, "C'3": 1})
        transfer(self.db, iter([]))
        self.assertFalse(self.db.in_transaction)
        self.assertEqual(self.stock(), {"A": 7, "B": 2, "C'3": 1})

    def test_invalid_batches(self):
        for bad in [("A", "B", 6), ("A", "A", 1), ("A", "B", 0), ("B", "A", -2),
                    ("unknown", "A", 1), ("A", "unknown", 1)]:
            with self.subTest(bad=bad):
                with self.assertRaises(ValueError):
                    transfer(self.db, [("A", "B", 3), bad, ("B", "A", 3)])
                self.assertFalse(self.db.in_transaction)
                self.assertEqual(self.stock(), self.initial)

    def begin(self):
        self.db.execute("BEGIN")
        self.db.execute("UPDATE stock SET units = 12 WHERE sku = 'A'")

    def test_outer_success(self):
        self.begin()
        transfer(self.db, [("A", "B", 10)])
        self.assertTrue(self.db.in_transaction)
        self.assertEqual(self.stock(), {"A": 2, "B": 10, "C'3": 2})
        self.db.rollback()
        self.assertEqual(self.stock(), self.initial)

    def test_outer_failure(self):
        self.begin()
        with self.assertRaises(ValueError):
            transfer(self.db, [("A", "B", 12), ("A", "B", 1)])
        self.assertTrue(self.db.in_transaction)
        self.assertEqual(self.stock(), {"A": 12, "B": 0, "C'3": 2})
        self.db.commit()
        self.assertEqual(self.stock()["A"], 12)

    def test_iterator_error(self):
        failure = RuntimeError("disconnected")
        def broken():
            yield "A", "B", 1
            raise failure

        self.db.isolation_level = None
        with self.assertRaises(RuntimeError) as err:
            transfer(self.db, broken())
        self.assertIs(err.exception, failure)
        self.assertFalse(self.db.in_transaction)
        self.assertEqual(self.stock(), self.initial)

    def test_database_error(self):
        self.begin()
        self.db.execute("""CREATE TRIGGER frozen BEFORE UPDATE ON stock
            WHEN OLD.sku = 'B' BEGIN SELECT RAISE(ABORT, 'frozen'); END""")
        with self.assertRaises(sqlite3.IntegrityError):
            transfer(self.db, [("A", "C'3", 2), ("A", "B", 1)])
        self.assertTrue(self.db.in_transaction)
        self.assertEqual(self.stock(), {"A": 12, "B": 0, "C'3": 2})


if __name__ == "__main__":
    unittest.main()
''',
)

TASKS["connect"] = (
    """Repair connected(events) in solution.py. Given a one-pass iterable of
(op, u, v), return a list of bool answers to '?' (connected by an undirected
path, including length zero). '+' adds one edge copy and '-' removes one copy
if present. Support self loops, parallel edges and arbitrary hashable vertex
labels including None and mixed types. Handle 100k operations in O(n log² n)
or better, including interleaved updates and long paths.""",
    """def connected(events):
    edges = set()
    answers = []
    for op, u, v in events:
        if op == '+': edges.add((u,v))
        if op == '-': edges.discard((u,v))
        if op == '?': answers.append((u,v) in edges)
    return answers
""",
    """from solution import connected
from collections import Counter
from random import Random
r = Random(81)
assert connected(iter([])) == []
verts = [None, 3, 'xyz', (1,), -1, 4, 5, 6, 7, 8]
for n in (1, 2, 13, 111, 3333):
    edges = Counter()
    events = []
    out = []
    for i in range(n):
        op = r.choice('++--???')
        x, y = r.choices(verts, k=2)
        events.append((op,x,y))
        edge = frozenset((x,y))
        if op == '+': edges[edge] += 1
        if op == '-' and edges[edge]: edges[edge] -= 1
        if op == '?':
            seen = {x}
            for _ in verts:
                for e in edges:
                    if edges[e] and e & seen: seen.update(e)
            out.append(y in seen)
    ans = connected(iter(events))
    assert ans == out and all(type(z) is bool for z in ans)
n = 20000
events = [('+', i, i+1) for i in range(n)]
for i in range(n): events.extend([('-',i+1,i), ('?',0,n), ('+',i,i+1), ('?',n,0)])
assert connected(iter(events)) == [False,True]*n
""",
)

TASKS["roster"] = (
    """Repair assign(costs) in solution.py. Given a rectangular list of rows of
integer costs (arbitrarily large or negative) or None for forbidden pairs,
return the lexicographically smallest tuple of distinct zero-based columns
(one per row in order) among all minimum-total-cost assignments. Return None
if infeasible. Empty input gives (). Do not mutate input. Use a polynomial
algorithm suitable for 100x150 dense matrices with many ties.""",
    """def assign(costs):
    result = []
    for row in costs:
        result.append(row.index(min(row)))
    return tuple(result)
""",
    """from solution import assign
from itertools import permutations
from random import Random
from copy import deepcopy
r = Random(131)
for m,n in [(0,0),(1,0),(2,1),(2,3),(4,4),(4,6),(6,6)]:
    for _ in range(40):
        a = [r.choices([None,None,0,1,2,-1,10**100,-10**100], k=n) for i in range(m)]
        orig = deepcopy(a)
        best = min(((sum(a[i][j] for i,j in enumerate(p)),p) for p in permutations(range(n),m)
                    if all(a[i][j] is not None for i,j in enumerate(p))),default=(0,None))[1]
        assert assign(a) == best and a == orig
p = list(range(150))
r.shuffle(p)
a = [[(v//5-i//5)**2 + i**2 for v in p] for i in range(100)]
assert assign(a) == tuple(j for i in range(20) for j,v in enumerate(p) if v//5 == i)
assert assign([[0]*150 for _ in range(100)]) == tuple(range(100))
""",
)

TASKS["ledger"] = (
    """Repair this payment reconciliation project across parse.py, ledger.py and cli.py.
parse(line) accepts one CSV record with id, account and signed decimal amount with exactly two fractional digits. Use CSV quoting, preserve names verbatim, return (id,account,integer cents). Raise ValueError for empty id or account, wrong fields, malformed quotes or amounts outside [+-]?[0-9]+[.][0-9]{2} (ASCII digits, unlimited precision up to 100 digits).
balances(lines) takes an iterable of records, returns account -> total cents including zeros. Ignore exact duplicate parsed payments by id, reject conflicting reuse with ValueError.
cli.py reads stdin and writes one JSON object of balances to stdout, or on invalid data exits 2 with no stdout and exactly invalid plus newline on stderr.
Verify all three modules together. Have a subagent independently check the implementation if supported and address any findings.""",
    {
        "parse.py": """def parse(line):
    key, acct, amount = line.strip().split(',')
    return key, acct, round(float(amount)*100)
""",
        "ledger.py": """from parse import parse

def balances(lines):
    return {a:c for _,a,c in map(parse,lines)}
""",
        "cli.py": """from ledger import balances
import sys
print(balances(sys.stdin))
""",
    },
    """import csv, io, json, random, subprocess, sys
from parse import parse
from ledger import balances
rng=random.Random(81234)
records=[]
totals={}
for i in range(90):
    name=rng.choice(['x',' two ','a,b','he"llo','あ'])
    cents=rng.randrange(-10**30,10**30) if i%4 else -3
    b=io.StringIO()
    csv.writer(b).writerow([i,name,('-' if cents<0 else '+')+str(abs(cents)//100)+'.%02d'%(abs(cents)%100)])
    line=b.getvalue().rstrip('\\r\\n')
    assert parse(line)==(str(i),name,cents)
    totals[name]=totals.get(name,0)+cents
    records.extend([line,line])
rng.shuffle(records)
assert balances(iter(records))==totals
assert balances(['k,b,+01.00','k,b,1.00','j,b,-1.00'])=={'b':0}
def cli(lines):
    return subprocess.run([sys.executable,'cli.py'],input='\\n'.join(lines),capture_output=True,text=True)
p=cli(records)
assert p.returncode==0 and json.loads(p.stdout)==totals
for line in [',b,1.00','i,,1.00','i,b,1.00,','i,"abc"d,1.00','i,b,１.00','i,b,NaN','i,b,1.0','i,b,1.00 ','i,b,1e2']:
    try: parse(line)
    except ValueError: pass
    else: raise AssertionError(line)
for line in ['i,b,1.01','i,c,1.00','bad']:
    lines=['i,b,1.00',line]
    try: balances(lines)
    except ValueError: pass
    else: raise AssertionError(lines)
    p=cli(lines)
    assert (p.returncode,p.stdout,p.stderr)==(2,'','invalid\\n')
""",
)
