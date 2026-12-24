from reels import pack, unpack
from itertools import groupby, cycle, islice
from random import Random
r = Random(1471)

def layout(data, rows):
    at = {i:k for k,(i,j) in enumerate(rows) if not j}
    col = (data[i][j-1] for i,j in rows)
    return (tuple(map(len,data)), tuple(at[i] for i in range(len(data))),
            tuple((v,len(list(g))) for v,g in groupby(col)))

def oracle(data):
    def key(row):
        i,j = row
        mask = 0
        for v in islice(cycle(data[i]), j, j+2*sum(map(len,data))):
            yield v ^ mask
            if v >= 128: mask ^= 255
    rows = [(i,j) for i,s in enumerate(data) for j in range(len(s))]
    return layout(data, sorted(rows, key=lambda row: bytes(key(row))))

def check(data, expected):
    orig = data.copy()
    assert pack(data) == expected and data == orig
    decoded = unpack(expected)
    assert decoded == orig and all(type(s) is bytes for s in decoded)

check([], ((),(),()))
for _ in range(350):
    pool = [bytes(r.choices([0,1,128,255,r.randrange(256)], k=r.randint(1,6))) for _ in range(4)]
    data = [r.choice(pool)*r.randint(1,3) for _ in range(r.randint(1,6))]
    sizes, anchors, runs = packet = oracle(data)
    check(data, packet)
    for _ in range(3):
        bad = sizes, tuple(r.randrange(sum(sizes)) for n in sizes), runs
        if bad != packet:
            try: got = unpack(bad)
            except ValueError: continue
            assert oracle(got) == bad
# Every input for these lengths and this column alphabet is enumerable.
from itertools import product
for cut in range(1,7):
    valid = {}
    for bits in product([0,255],repeat=7):
        pair = [bytes(bits[:cut]),bytes(bits[cut:])]
        valid[oracle(pair)] = pair
    for _ in range(200):
        _, anchors, runs = r.choice(list(valid))
        if r.randrange(2): anchors = tuple(r.choices(range(7),k=2))
        packet = ((cut,7-cut),anchors,tuple(reversed(runs)))
        if packet in valid:
            assert unpack(packet) == valid[packet]
        else:
            try: unpack(packet)
            except ValueError: continue
            assert False
for bad in [((2,), (0,), ((1,1),(1,1))), ((2,), (1,), ((7,2),))]:
    try: unpack(bad)
    except ValueError: continue
    assert False

n = 80000
data = [b'\x80'*(n-1)+b'\xff']
# A marker after odd k high bytes beats every later marker, after even k loses.
order = list(range(1,n,2)) + list(range(n-2,-1,-2))
check(data, layout(data, [(0,n-1-k) for k in order]))
data = [b'ab'*30000] + [b'ba',b'abab']*3000
rows = [(i,j) for i,s in enumerate(data) for j in range(len(s))]
check(data, layout(data, sorted(rows,key=lambda p:data[p[0]][p[1]])))
open("_passed", "w").close()
