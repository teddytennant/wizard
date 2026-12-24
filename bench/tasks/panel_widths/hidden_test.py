from itertools import product
from random import Random
from panels import fit
r = Random(49177)

def check(nodes,total,expected):
    copy = nodes[:]
    assert fit(copy,total) == expected and copy == nodes

def shuffle(nodes):
    ids = list(range(len(nodes)))
    r.shuffle(ids)
    data = [None]*len(ids)
    for i,(parent,*spec) in enumerate(nodes):
        data[ids[i]] = (-1 if parent < 0 else ids[parent],*spec)
    return data,ids

def brute(nodes,total):
    parents = {v[0] for v in nodes}
    leaves = [i for i in range(len(nodes)) if i not in parents]
    best = None
    for values in product(*(range(nodes[i][1],nodes[i][2]+1) for i in leaves)):
        if sum(values) != total:
            continue
        size = [0]*len(nodes)
        for i,w in zip(leaves,values):
            while i >= 0:
                size[i] += w
                i = nodes[i][0]
        cost = 0
        for w,(_,lo,hi,t,a,b) in zip(size,nodes):
            if not lo <= w <= hi:
                break
            cost += (t-w)*a if w<t else (w-t)*b
        else:
            candidate = cost,list(values)
            if best is None or candidate < best:
                best = candidate
    check(nodes,total,best)

for n in range(1,12):
    for _ in range(45):
        parents = [-1]+[r.randrange(i) for i in range(1,n)]
        nodes = []
        for i,p in enumerate(parents):
            hi = r.randint(2,10) if i in parents else r.randint(0,3)
            lo = r.choice([0,0,r.randint(0,hi)])
            nodes.append((p,lo,hi,r.randrange(7),r.randrange(4),r.randrange(4)))
        brute(shuffle(nodes)[0],r.randrange(9))
brute([(3,0,4,0,0,0),(2,0,4,0,0,0),(3,1,4,2,1,1),(-1,0,6,7,2,0),(2,0,4,0,0,0)],5)
check([(-1,0,10**15,0,1,10**9)],10**15,(10**24,[10**15]))

# For small budgets, keep the cheapest whole vector at every width.
for _ in range(14):
    n = 127
    nodes,ids = shuffle([((i-1)//2,0,r.randint(9,55) if i<63 else r.randint(1,8),
                          r.randrange(18),r.randrange(6),r.randrange(6)) for i in range(n)])
    tables = {}
    for i in reversed(range(n)):
        k = ids[i]
        _,lo,hi,t,a,b = nodes[k]
        values = {}
        if i >= 63:
            for w in range(hi+1):
                values[w] = (0,[(k,w)])
        else:
            for x,(p,u) in tables[2*i+1].items():
                for y,(q,v) in tables[2*i+2].items():
                    if x+y <= hi:
                        candidate = p+q,sorted(u+v)
                        if x+y not in values or candidate < values[x+y]:
                            values[x+y] = candidate
        tables[i] = {w:(c+max((t-w)*a,(w-t)*b),path) for w,(c,path) in values.items()}
    for total,(cost,path) in tables[0].items():
        check(nodes,total,(cost,[w for k,w in path]))

# Each pair extends the previous group in two steps. Write S for the new
# group width and P for the previous one. Apart from constants the two
# leaves and first step cost a*P-c*(S-P). Each full group's miss costs
# more per unit than its combined linear terms, so all S hit their targets.
u = 10**10
nodes = []
size = 0
pairs = []
for i in range(12500):
    a,c = r.randrange(10**8),r.randrange(10**8)
    width = r.randint(1,2*u-1)
    size += width
    j = len(nodes)
    nodes.extend([(j+2,0,u,u,a+c,0), (j+3,0,u,u,c,0),
                  (j+3,0,10**15,0,0,a), (j+6 if i<12499 else -1,0,10**15,size,10**9,10**9)])
    pairs.append((j,width))
data,ids = shuffle(nodes)
leaves = []
size = cost = 0
for j,width in pairs:
    x = max(0,width-u) if ids[j] < ids[j+1] else min(width,u)
    y = width-x
    leaves.extend([(ids[j],x),(ids[j+1],y)])
    cost += nodes[j][4]*(u-x)+nodes[j+1][4]*(u-y)+nodes[j+2][5]*(size+x)
    size += width
check(data,size,(cost,[v for k,v in sorted(leaves)]))
check(data,10**15,None)
open("_passed", "w").close()
