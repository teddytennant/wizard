from trails import Trails
from random import Random
r = Random(98163)

def walk(a,b):
    todo = [[a]]
    for path in todo:
        if path[-1] == b:
            return path
        todo.extend(path+[i] for i in g[path[-1]] if i not in path)

for n in (1,2,7,18,47):
    g = [set() for _ in range(n)]
    p = r.choices(range(-4,6),k=n)
    original, initial = p[:], p[:]
    t = Trails(original)
    for _ in range(3500):
        a,b = r.choices(range(n),k=2)
        op = r.randrange(8)
        if op == 0:
            p[a] = r.choice([-10**12,10**12,r.randint(-5,5)])
            t.set(a,p[a])
        elif op <= 2:
            add = not walk(a,b)
            assert t.join(a,b) is add
            if add:
                g[a].add(b); g[b].add(a)
        elif op == 3:
            if g[a] and r.randrange(2):
                b = r.choice(sorted(g[a]))
            assert t.split(a,b) is (b in g[a])
            g[a].discard(b); g[b].discard(a)
        else:
            cap = r.choice([0,7,10**15,r.randrange(20)])
            q = r.randint(0,cap)
            got = t.ride(a,b,q,cap)
            expected = None
            for i in walk(a,b) or []:
                q = min(cap,q+p[i])
                expected = (q,None) if q >= 0 else (None,i)
                if q < 0:
                    break
            assert got == expected
    assert original == initial
# Chain of reversible sections. Each (+3,-3) train clamps to cap-3
# going forward, and is identity (requires 3 at entry) going backward.
m = 48
p = [0]+[3,-3]*500
t = Trails(p*m)
chain = [(i,i+1000) for i in range(0,m*1001,1001)]
gates = dict.fromkeys(range(0,m*1001,1001),0)
for i in range(m*1001-1):
    assert t.join(i,i+1)
for _ in range(8000):
    i,j = sorted(r.sample(range(1,m),2))
    a,b,c,d = chain[i-1][1],chain[i][0],chain[j-1][1],chain[j][0]
    assert t.split(a,b) and t.split(c,d) and t.join(a,c) and t.join(b,d)
    chain[i:j] = [(y,x) for x,y in reversed(chain[i:j])]
    gate = min(r.choice(chain))
    gates[gate] = r.randrange(-30,31)
    t.set(gate,gates[gate])
    cap = r.randrange(3,500)
    q = r.randint(0,cap)
    chain = [(y,x) for x,y in reversed(chain)]
    got = t.ride(chain[0][0],chain[-1][1],q,cap)
    for x,y in chain:
        if x > y and q < 3:
            assert got == (None,x)
            break
        q = min(cap,q+gates[min(x,y)])
        if q < 0:
            assert got == (None,min(x,y))
            break
        if x < y:
            q = min(q,cap-3)
    else:
        assert got == (q,None)
open("_passed", "w").close()
