from shifts import audit
from itertools import product
from random import Random
r = Random(44022)
bit = lambda: r.randrange(2)
for _ in range(200):
    n = r.randint(1,9)
    costs = [(r.randrange(3),r.randrange(3)) for i in range(n)]
    f = [bit() for i in range(n)]
    fees = []
    for k in range(r.randrange(4*n) if n>1 else 0):
        i,j = r.sample(range(n),2)
        a = bit()
        fees.append((i,a,j,a^1^f[i]^f[j],r.randrange(5)))
    scores = {s:sum(row[x] for row,x in zip(costs,s)) +
              sum(w for i,a,j,b,w in fees if s[i]==a and s[j]==b)
              for s in product(range(2),repeat=n)}
    best = min(scores.values())
    wins = [s for s,v in scores.items() if v==best]
    probes = [(r.randrange(n),bit(),r.randrange(n),bit()) for _ in range(60)]
    ans = []
    for i,a,j,b in probes:
        keep = [s for s in wins if s[i]==a and s[j]==b]
        ans.append(sum(len(set(c))==1 for c in zip(*keep)) if keep else None)
    assert audit(costs,fees,probes) == (best,''.join(map(str,min(wins))),ans)

# After undoing flips each edge costs w plus w for a descent. Optima are
# monotone grids; a pin fixes a corner rectangle. Include a very deep strip.
for h,w in [(1,6000),(80,100)]:
    n = h*w
    f = [bit() if i%w+i//w >= w//2 else 0 for i in range(n)]
    costs, fees, base, canonical = [[0,0] for _ in f], [], 0, []
    for i in range(n):
        x,y = divmod(i,w)
        canonical.append(f[i] or (x and canonical[i-w]) or (y and canonical[i-1]))
        for j in ([i-w] if x else []) + ([i-1] if y else []):
            v = 10**8 if h==1 else r.randint(1,10**8)
            base += v
            costs[j][1^f[j]] += v
            costs[i][f[i]] += v
            fees.append((j,f[j],i,1^f[i],v))
    probes, ans = [], []
    for _ in range(80000):
        i,j = r.choices(range(n),k=2)
        a,b = bit(),bit()
        probes.append((i,a^f[i],j,b^f[j]))
        x,y = divmod(i,w); u,v = divmod(j,w)
        if a: x,y,u,v = h-1-x,w-1-y,h-1-u,w-1-v
        area = (x+1)*(y+1)
        if a==b:
            ans.append(area+(u+1)*(v+1)-(min(x,u)+1)*(min(y,v)+1))
        else:
            ans.append(None if u<=x and v<=y else area+(h-u)*(w-v))
    bits = ''.join(str(a^b) for a,b in zip(f,canonical))
    assert audit(list(map(tuple,costs)),fees,probes) == (base,bits,ans)
open("_passed", "w").close()
