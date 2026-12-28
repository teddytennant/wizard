from delta import plan
from random import Random


def check(base, target):
    # Shortest paths through the DAG of prefixes, retaining full tie keys.
    best = [(0, 0, (), [])]
    for j in range(1, len(target)+1):
        paths = []
        for i, (cost, count, key, ops) in enumerate(best):
            data = target[i:j]
            paths.append((cost+2+j-i, count+1, key+((1, i-j),), ops+[('add', data)]))
            p = base.find(data)
            if p >= 0:
                paths.append((cost+5, count+1, key+((0, i-j, p),), ops+[('copy', p, j-i)]))
        best.append(min(paths))
    assert plan(base, target) == best[-1][-1], (base, target)


r = Random(3312)
for b, t in [(b'', b''), (b'__abc', b'abc'), (b'qqqq', b'xqqqqy'),
             (b'abc!abcdef!defghijkl', b'abcdefghijkl'), (bytes(range(256)), bytes(range(30)))]:
    check(b, t)
for _ in range(450):
    alphabet = r.choice([2, 3, 9, 256])
    b = bytes(r.randrange(alphabet) for _ in range(r.randrange(60)))
    t = bytearray()
    for _ in range(r.randrange(9)):
        p = r.randrange(len(b)+1)
        t.extend(b[p:p+r.randrange(13)] if r.randrange(3) else r.randbytes(r.randrange(7)))
    check(b, bytes(t))

m = 65535
s = b'AB'*59000
assert plan(b'A'*100000, s) == [('add', s[:m]), ('add', s[m:])]
assert plan(s, s) == [('copy', 0, m), ('copy', 1, len(s)-m)]
assert plan(s, s[:m+2]) == [('copy', 0, m), ('add', b'BA')]
# Disjoint shuffled blocks with a compulsory literal between each pair.
base = bytes(r.randrange(1,256) for _ in range(110000))
starts = list(range(0, len(base), 55))
r.shuffle(starts)
blocks = [base[i:i+55] for i in starts]
ops = [('copy', base.index(blocks[0]), 55)]
for block in blocks[1:]:
    ops.extend([('add', b'\0'), ('copy', base.index(block), 55)])
assert plan(base, b'\0'.join(blocks)) == ops
# Huge candidate sets with long common prefixes, interrupted by novel bytes.
base = b'a'*58000 + b'b' + b'a'*60000 + b'c'
parts = [b'a'*r.randrange(2500, 5400)+c for c in (b'b', b'c')*10]
ops = []
for block in parts:
    if ops:
        ops.append(('add', b'!'))
    ops.append(('copy', base.index(block), len(block)))
assert plan(base, b'!'.join(parts)) == ops
open("_passed", "w").close()
