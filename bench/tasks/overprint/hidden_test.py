from solution import layers
from random import Random
from itertools import pairwise


def brute(rs):
    xs = sorted({x for a,b,c,d in rs for x in (a,c)})
    ys = sorted({y for a,b,c,d in rs for y in (b,d)})
    area, edge = [0,0,0], [0,0,0]
    cells = {}
    for i,(x,X) in enumerate(pairwise(xs)):
        for j,(y,Y) in enumerate(pairwise(ys)):
            k = min(2, sum(a<=x<c and b<=y<d for a,b,c,d in rs))
            cells[i,j] = k
            area[k] += (X-x)*(Y-y)
    for (i,j), k in cells.items():
        for sign in (-1,1):
            if k != cells.get((i+sign,j)):
                edge[k] += ys[j+1]-ys[j]
            if k != cells.get((i,j+sign)):
                edge[k] += xs[i+1]-xs[i]
    return ((area[1],edge[1]), (area[2],edge[2]))


def check(rs, want=None):
    if want is None:
        want = brute(rs)
    got = layers(iter(rs))
    assert got == want and all(type(x) is int for p in got for x in p), (rs[:12],want,got)


check([])
box = (-3,-2,5,9)
check([box]*2)
check([box]*5 + [(0,1,2,3)])
for bad in [(0,1,-1,2), (1,2,2,1), (3,0,3,-1), (3,1,0,1)]:
    try:
        layers(iter([box,box,bad]))
    except ValueError:
        continue
    raise AssertionError(bad)
check([(0,0,0,3),(0,3,4,3)])
check([box, (0,1,2,3),(-1,0,4,7)])
check([(0,0,2,1)]*2 + [(2,0,4,1)]*3 + [(4,1,6,2)])
check([(0,0,1,4),(1,1,3,5), (0,2,1,5),(1,0,2,2),(1,2,2,3)])
check([(1,1,7,2),(2,2,3,5),(5,2,6,5),(1,5,7,6)]*2)
check([(-9,-9,9,9)] + [(-9,i,9,i+1) for i in range(-9,9)])

r = Random(706)
for _ in range(420):
    scale = r.choice([1,1,1,10**71])
    coords = [-3*scale,-2*scale,0,1,3,4,4+scale,9*scale]
    rs = []
    for j in range(r.randrange(1,24)):
        a,c = sorted(r.choices(coords,k=2))
        b,d = sorted(r.choices(coords,k=2))
        rs.extend([(a,b,c,d)] * r.choice([1,1,1,2,3]))
    r.shuffle(rs)
    check(rs)

# Cross-hatch: every vertical/horizontal pair intersects. The outside edge of
# the sheet also contributes where a singly-covered strip reaches it.
n,m = 13001,11713
W,H = 10**19,10**18
xs = [(i*23,i*23+1+i%21) for i in range(1,n+1)]
ys = [(i*31,i*31+3+i%26) for i in range(1,m+1)]
x = sum(b-a for a,b in xs)
y = sum(b-a for a,b in ys)
rs = [(a,0,b,H) for a,b in xs] + [(0,a,W,b) for a,b in ys]
r.shuffle(rs)
check(rs, ((x*(H-y)+y*(W-x), 2*(n*H+m*W+x+y)), (x*y, 2*(n*y+m*x))))

# Strictly increasing lower and upper corners: double coverage is the union
# of adjacent intersections. Both unions are orthogonally convex, with no
# shared boundary of positive length. Each new rectangle overlaps the prior
# union in exactly its overlap with its immediate predecessor.
def staircase(rs):
    area = 0
    prev = None
    for a,b,c,d in rs:
        area += (c-a)*(d-b)
        if prev:
            area -= (prev[2]-a)*(prev[3]-b)
        prev = a,b,c,d
    return area, 2*(c-rs[0][0]+d-rs[0][1])


rs = [(7*i,11*i, 130003+9*i, 113771+15*i) for i in range(25000)]
a,p = staircase(rs)
b,q = staircase([(v[0],v[1],u[2],u[3]) for u,v in pairwise(rs)])
r.shuffle(rs)
check(rs, ((a-b,p+q),(b,q)))
open("_passed", "w").close()
